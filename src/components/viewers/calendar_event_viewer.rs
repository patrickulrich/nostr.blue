//! Event Detail Page
//!
//! Display detailed view of a calendar event or live activity
use crate::components::{icons::MoreHorizontalIcon, ClientInitializing, ConfirmModal};
use crate::hooks::use_relay_subscription_opts;
use crate::routes::Route;
use crate::stores::calendar_store::{CalendarEventComment, UnifiedEvent};
use crate::stores::{auth_store, calendar_store, nostr_client, profiles};
use crate::utils::ics::{download_ics, export_event_to_ics};
use crate::utils::nip52::{is_online_location, parse_calendar_rsvp, RsvpStatus, KIND_CALENDAR_RSVP};
use crate::utils::nip53::{LiveActivityEvent, RoomPresence, KIND_ROOM_PRESENCE};
use crate::utils::truncate_pubkey;
use dioxus::prelude::*;
use dioxus_primitives::toast::{consume_toast, ToastOptions};
use nostr_sdk::relay::ReqExitPolicy;
use nostr_sdk::relay::{SubscribeAutoCloseOptions};
use nostr_sdk::prelude::{EventId, Filter, Kind};
use std::collections::HashSet;
use std::time::Duration;
#[component]
pub fn CalendarEventViewer(naddr: String, from: Option<String>) -> Element {
    let mut event = use_signal(|| None::<UnifiedEvent>);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut export_error = use_signal(|| None::<String>);
    let mut rsvp_status = use_signal(|| None::<RsvpStatus>);
    let mut rsvp_loading = use_signal(|| false);
    let mut rsvp_count = use_signal(|| 0usize);
    let mut room_presence = use_signal(Vec::<RoomPresence>::new);
    let mut parent_space_url = use_signal(|| None::<String>);
    let mut comments = use_signal(Vec::<CalendarEventComment>::new);
    let mut comments_loading = use_signal(|| false);
    let mut comment_input = use_signal(String::new);
    let mut comment_posting = use_signal(|| false);
    let mut comment_error = use_signal(|| None::<String>);
    let mut is_menu_open = use_signal(|| false);
    let mut is_broadcasting = use_signal(|| false);
    let mut show_delete_confirm = use_signal(|| false);
    let mut is_deleting = use_signal(|| false);
    let is_copying = use_signal(|| false);
    let toast = consume_toast();
    let nav = navigator();
    let back_route = match from.as_deref() {
        Some("calendar") => Route::Calendar {},
        _ => Route::Events {},
    };
    use_effect(move || {
        let naddr_clone = naddr.clone();
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        log::info!(
            "[CalendarEventDetail] Effect triggered, client_initialized={}, naddr={}",
            client_initialized,
            naddr_clone
        );
        if !client_initialized {
            log::info!("[CalendarEventDetail] Client not initialized, waiting...");
            return;
        }
        spawn(async move {
            log::info!(
                "[CalendarEventDetail] Starting fetch for naddr: {}",
                naddr_clone
            );
            loading.set(true);
            error.set(None);
            match calendar_store::fetch_unified_event_by_naddr(&naddr_clone).await {
                Ok(Some(unified_event)) => {
                    log::info!(
                        "[CalendarEventDetail] Successfully fetched event: {}",
                        unified_event.title()
                    );
                    let coord = unified_event.coordinate().to_string();
                    event.set(Some(unified_event.clone()));
                    if unified_event.is_calendar_event() {
                        comments_loading.set(true);
                        let (rsvp_result, comment_result) = futures::join!(
                            calendar_store::fetch_event_rsvps(&coord),
                            calendar_store::fetch_event_comments(&coord),
                        );
                        if let Ok(rsvps) = rsvp_result {
                            rsvp_count.set(rsvps.len());
                        }
                        if let Some(my_rsvp) = calendar_store::get_my_rsvp(&coord) {
                            rsvp_status.set(Some(my_rsvp.status));
                        }
                        match comment_result {
                            Ok(event_comments) => {
                                comments.set(event_comments);
                            }
                            Err(e) => {
                                log::error!("Failed to fetch comments: {}", e);
                                comment_error.set(Some("Failed to load comments".to_string()));
                            }
                        }
                        comments_loading.set(false);
                    } else {
                        async fn fetch_parent_space_url(
                            unified_event: &UnifiedEvent,
                        ) -> Option<String> {
                            if let UnifiedEvent::Live(LiveActivityEvent::Meeting(ref meeting)) =
                                unified_event
                            {
                                if let Some(ref space_coord) = meeting.space_coordinate {
                                    let parts: Vec<&str> =
                                        space_coord.splitn(3, ':').collect();
                                    if parts.len() >= 3 {
                                        use nostr::prelude::*;
                                        if let Ok(pk) = PublicKey::from_hex(parts[1]) {
                                            let coordinate =
                                                Coordinate::new(Kind::Custom(30312), pk)
                                                    .identifier(parts[2]);
                                            let nip19 =
                                                Nip19Coordinate::new(coordinate, vec![]);
                                            if let Ok(naddr_str) = nip19.to_bech32() {
                                                if let Ok(Some(UnifiedEvent::Live(
                                                    LiveActivityEvent::Space(space),
                                                ))) = calendar_store::fetch_unified_event_by_naddr(
                                                    &naddr_str,
                                                )
                                                .await
                                                {
                                                    return Some(space.service_url);
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            None
                        }
                        let (presence_result, parent_url) = futures::join!(
                            calendar_store::fetch_room_presence(&coord, 300),
                            fetch_parent_space_url(&unified_event),
                        );
                        if let Ok(presence) = presence_result {
                            log::info!(
                                "[CalendarEventDetail] Found {} users present",
                                presence.len()
                            );
                            room_presence.set(presence);
                        }
                        if let Some(url) = parent_url {
                            log::info!(
                                "[CalendarEventDetail] Found parent space service_url: {}",
                                url
                            );
                            parent_space_url.set(Some(url));
                        }
                    }
                }
                Ok(None) => {
                    log::warn!(
                        "[CalendarEventDetail] Event not found for naddr: {}",
                        naddr_clone
                    );
                    error.set(Some("Event not found".to_string()));
                }
                Err(e) => {
                    log::error!("[CalendarEventDetail] Fetch error: {}", e);
                    error.set(Some(e));
                }
            }
            loading.set(false);
        });
    });
    let seen_rsvp_ids: Signal<HashSet<nostr::event::EventId>> = use_signal(HashSet::new);
    let seen_comment_ids: Signal<HashSet<nostr::event::EventId>> = use_signal(HashSet::new);
    let sub_coord = event.read().as_ref().map(|e| e.coordinate().to_string());
    let sub_coord_for_presence = sub_coord.clone();
    {
        let mut rsvp_count = rsvp_count;
        let mut rsvp_status = rsvp_status;
        let mut seen_rsvp_ids = seen_rsvp_ids;
        let mut comments = comments;
        let mut seen_comment_ids = seen_comment_ids;
        let my_pubkey = auth_store::get_pubkey();
        let sub_coord_for_comments = sub_coord.clone();
        use_relay_subscription_opts(
            sub_coord.map(|coord| {
                Filter::new()
                    .kinds([
                        Kind::Custom(KIND_CALENDAR_RSVP),
                        Kind::Custom(1111),
                    ])
                    .custom_tag(
                        nostr::filter::SingleLetterTag::LOWERCASE_A,
                        coord,
                    )
                    .limit(0)
            }),
            Some(
                SubscribeAutoCloseOptions::default()
                    .exit_policy(ReqExitPolicy::WaitDurationAfterEOSE(
                        std::time::Duration::from_secs(300),
                    )),
            ),
            move |event: &nostr::event::Event| {
                match event.kind.as_u16() {
                    KIND_CALENDAR_RSVP => {
                        if !seen_rsvp_ids.write().insert(event.id) {
                            return;
                        }
                        if let Ok(rsvp) = parse_calendar_rsvp(event) {
                            log::info!(
                                "[CalendarEventDetail] Real-time RSVP from {}",
                                rsvp.pubkey
                            );
                            let current = *rsvp_count.peek();
                            rsvp_count.set(current + 1);
                            if my_pubkey.as_ref() == Some(&rsvp.pubkey) {
                                rsvp_status.set(Some(rsvp.status));
                            }
                        }
                    }
                    1111 => {
                        if !seen_comment_ids.write().insert(event.id) {
                            return;
                        }
                        let coord = match sub_coord_for_comments.as_ref() {
                            Some(c) => c,
                            None => return,
                        };
                        let has_tag_value = |tag_name: &str, expected: &str| -> bool {
                            event.tags.iter().any(|t| {
                                t.as_slice().first().map(|s| s.as_str()) == Some(tag_name)
                                    && t.as_slice().get(1).map(|s| s.as_str()) == Some(expected)
                            })
                        };
                        if !has_tag_value("A", coord) {
                            return;
                        }
                        log::info!(
                            "[CalendarEventDetail] Real-time comment from {}",
                            event.pubkey
                        );
                        let comment = CalendarEventComment {
                            event_id: event.id.to_hex(),
                            pubkey: event.pubkey.to_hex(),
                            content: ammonia::clean(&event.content),
                            created_at: event.created_at.as_secs(),
                        };
                        let mut current = comments.peek().clone();
                        current.insert(0, comment);
                        current.sort_by_key(|b| std::cmp::Reverse(b.created_at));
                        comments.set(current);
                    }
                    _ => {}
                }
            },
        );
    }
    {
        let mut room_presence = room_presence;
        let mut seen_presence_ids: Signal<HashSet<nostr::event::EventId>> = use_signal(HashSet::new);
        use_relay_subscription_opts(
            sub_coord_for_presence.map(|coord| {
                Filter::new()
                    .kind(Kind::Custom(KIND_ROOM_PRESENCE))
                    .custom_tag(
                        nostr::filter::SingleLetterTag::LOWERCASE_A,
                        coord,
                    )
                    .since(nostr::types::time::Timestamp::now() - 300)
                    .limit(0)
            }),
            Some(
                SubscribeAutoCloseOptions::default()
                    .exit_policy(ReqExitPolicy::WaitDurationAfterEOSE(
                        std::time::Duration::from_secs(300),
                    )),
            ),
            move |event: &nostr::event::Event| {
                if !seen_presence_ids.write().insert(event.id) {
                    return;
                }
                if let Ok(presence) =
                    crate::utils::nip53::parse_room_presence(event)
                {
                    log::info!(
                        "[CalendarEventDetail] Real-time presence update from {}",
                        presence.pubkey
                    );
                    let mut current = room_presence.peek().clone();
                    if let Some(existing) =
                        current.iter_mut().find(|p| p.pubkey == presence.pubkey)
                    {
                        *existing = presence;
                    } else {
                        current.push(presence);
                    }
                    room_presence.set(current);
                }
            },
        );
    }
    let handle_rsvp = move |status: RsvpStatus| {
        let Some(evt) = event.read().as_ref().cloned() else {
            return;
        };
        spawn(async move {
            rsvp_loading.set(true);
            let (coord, author) = match &evt {
                UnifiedEvent::Calendar(e) => (e.coordinate.clone(), e.pubkey.clone()),
                UnifiedEvent::Live(_) => {
                    rsvp_loading.set(false);
                    return;
                }
            };
            match calendar_store::publish_rsvp(&coord, &author, status, "").await {
                Ok(_) => {
                    rsvp_status.set(Some(status));
                    let current = *rsvp_count.read();
                    if rsvp_status.read().is_none() {
                        rsvp_count.set(current + 1);
                    }
                }
                Err(e) => {
                    log::error!("Failed to publish RSVP: {}", e);
                }
            }
            rsvp_loading.set(false);
        });
    };
    let handle_comment_submit = move |_| {
        let content = comment_input.read().trim().to_string();
        if content.is_empty() {
            return;
        }
        let Some(evt) = event.read().as_ref().cloned() else {
            return;
        };
        let coord = match &evt {
            UnifiedEvent::Calendar(e) => e.coordinate.clone(),
            UnifiedEvent::Live(_) => return,
        };
        spawn(async move {
            comment_posting.set(true);
            comment_error.set(None);
            match calendar_store::publish_event_comment(&coord, &content).await {
                Ok(_) => {
                    comment_input.set(String::new());
                    match calendar_store::fetch_event_comments(&coord).await {
                        Ok(event_comments) => {
                            comments.set(event_comments);
                        }
                        Err(e) => {
                            log::warn!("Comment posted but failed to refresh comments: {}", e);
                            if let Some(my_pubkey) = auth_store::get_pubkey() {
                                let now = crate::platform::timestamp::now_secs();
                                let temp_id = format!("temp-{}-{}", now, uuid::Uuid::new_v4(),);
                                let sanitized_content = ammonia::clean(&content);
                                let optimistic_comment = CalendarEventComment {
                                    event_id: temp_id,
                                    pubkey: my_pubkey,
                                    content: sanitized_content.to_string(),
                                    created_at: now,
                                };
                                let mut current_comments = comments.read().clone();
                                current_comments.insert(0, optimistic_comment);
                                comments.set(current_comments);
                            }
                        }
                    }
                }
                Err(e) => {
                    log::error!("Failed to publish comment: {}", e);
                    comment_error.set(Some(format!("Failed to post comment: {}", e)));
                }
            }
            comment_posting.set(false);
        });
    };
    rsx! {
        div {
            class: "min-h-screen",
            onclick: move |_| {
                if *is_menu_open.read() {
                    is_menu_open.set(false);
                }
            },
            div { class: "sticky top-0 z-20 bg-background/95 backdrop-blur border-b border-border",
                div { class: "px-4 py-3 flex items-center justify-between",
                    div { class: "flex items-center gap-3",
                        Link {
                            to: back_route.clone(),
                            class: "p-2 -ml-2 hover:bg-accent rounded-lg transition",
                            svg {
                                class: "w-5 h-5",
                                xmlns: "http://www.w3.org/2000/svg",
                                fill: "none",
                                view_box: "0 0 24 24",
                                stroke: "currentColor",
                                stroke_width: "2",
                                path {
                                    stroke_linecap: "round",
                                    stroke_linejoin: "round",
                                    d: "M10 19l-7-7m0 0l7-7m-7 7h18",
                                }
                            }
                        }
                        h1 { class: "text-lg font-bold", "Event Details" }
                    }
                    if event.read().is_some() {
                        div { class: "relative",
                            button {
                                class: "p-2 rounded-full hover:bg-accent transition-colors text-muted-foreground hover:text-foreground",
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    is_menu_open.set(!is_menu_open());
                                },
                                MoreHorizontalIcon { class: "h-5 w-5".to_string(), filled: false }
                            }
                            if *is_menu_open.read() {
                                div {
                                    class: "absolute right-0 mt-2 w-52 bg-background border border-border rounded-lg shadow-lg z-50 py-1",
                                    onclick: move |e: MouseEvent| {
                                        e.stop_propagation();
                                    },
                                    if let Some(ref evt) = *event.read() {
                                        {
                                            let is_own = auth_store::get_pubkey()
                                                .map(|pk| pk == evt.pubkey())
                                                .unwrap_or(false);
                                            let is_calendar = evt.is_calendar_event();
                                            let event_id_hex = {
                                                match evt {
                                                    UnifiedEvent::Calendar(ref cal) => cal.event_id.clone(),
                                                    UnifiedEvent::Live(crate::utils::nip53::LiveActivityEvent::Meeting(ref m)) => m.event_id.clone(),
                                                    UnifiedEvent::Live(crate::utils::nip53::LiveActivityEvent::Space(ref s)) => s.event_id.clone(),
                                                }
                                            };
                                            let naddr_val = evt.naddr().to_string();
                                            let evt_clone = evt.clone();
                                            rsx! {
                                                if is_own && is_calendar {
                                                    Link {
                                                        to: Route::CalendarEventNew { edit_naddr: Some(naddr_val.clone()) },
                                                        class: "w-full text-left px-4 py-2 hover:bg-accent transition-colors flex items-center gap-2 text-sm",
                                                        onclick: move |_| is_menu_open.set(false),
                                                        "Edit Event"
                                                    }
                                                }
                                                if is_own {
                                                    button {
                                                        class: "w-full text-left px-4 py-2 hover:bg-accent transition-colors flex items-center gap-2 text-sm",
                                                        disabled: *is_broadcasting.read(),
                                                        onclick: move |e: MouseEvent| {
                                                            e.stop_propagation();
                                                            if *is_broadcasting.read() { return; }
                                                            let eid = event_id_hex.clone();
                                                            let toast_api = toast;
                                                            is_broadcasting.set(true);
                                                            is_menu_open.set(false);
                                                            spawn(async move {
                                                                let filter = Filter::new().id(
                                                                    EventId::from_hex(&eid).unwrap_or_else(|_| {
                                                                        EventId::from_byte_array([0; 32])
                                                                    })
                                                                ).limit(1);
                                                                match nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10)).await {
                                                                    Ok(events) => {
                                                                        if let Some(raw_event) = events.into_iter().next() {
                                                                            let mut relay_urls = crate::stores::relay::get_write_relays();
                                                                            relay_urls.extend(crate::stores::relay::BROADCAST_RELAYS.read().clone());
                                                                            relay_urls.retain(|url| !crate::stores::relay::is_relay_blocked(url));
                                                                            let mut seen = HashSet::new();
                                                                            relay_urls.retain(|url| seen.insert(url.trim_end_matches('/').to_string()));
                                                                            if relay_urls.is_empty() {
                                                                                toast_api.warning(
                                                                                    "No relays configured".to_string(),
                                                                                    ToastOptions::new()
                                                                                        .description("Add write relays or broadcast relays in Settings")
                                                                                        .duration(Duration::from_secs(3))
                                                                                        .permanent(false),
                                                                                );
                                                                            } else {
                                                                                match nostr_client::broadcast_presigned_event(raw_event, relay_urls).await {
                                                                                    Ok(result) => {
                                                                                        if result.is_success() {
                                                                                            toast_api.success(
                                                                                                "Broadcast queued".to_string(),
                                                                                                ToastOptions::new().duration(Duration::from_secs(3)).permanent(false),
                                                                                            );
                                                                                        } else {
                                                                                            toast_api.error(
                                                                                                "Broadcast failed".to_string(),
                                                                                                ToastOptions::new().duration(Duration::from_secs(3)).permanent(false),
                                                                                            );
                                                                                        }
                                                                                    }
                                                                                    Err(e) => {
                                                                                        toast_api.error(
                                                                                            "Broadcast failed".to_string(),
                                                                                            ToastOptions::new().description(e).duration(Duration::from_secs(3)).permanent(false),
                                                                                        );
                                                                                    }
                                                                                }
                                                                            }
                                                                        } else {
                                                                            toast_api.error(
                                                                                "Event not found on relays".to_string(),
                                                                                ToastOptions::new().duration(Duration::from_secs(3)).permanent(false),
                                                                            );
                                                                        }
                                                                    }
                                                                    Err(e) => {
                                                                        toast_api.error(
                                                                            "Failed to fetch event".to_string(),
                                                                            ToastOptions::new().description(e).duration(Duration::from_secs(3)).permanent(false),
                                                                        );
                                                                    }
                                                                }
                                                                is_broadcasting.set(false);
                                                            });
                                                        },
                                                        if *is_broadcasting.read() { "Broadcasting..." } else { "Broadcast" }
                                                    }
                                                }
                                                button {
                                                    class: "w-full text-left px-4 py-2 hover:bg-accent transition-colors flex items-center gap-2 text-sm",
                                                    onclick: move |e: MouseEvent| {
                                                        e.stop_propagation();
                                                        let naddr_str = naddr_val.clone();
                                                        let toast_api = toast;
                                                        spawn(async move {
                                                            let text = format!("nostr:{}", naddr_str);
                                                            match crate::platform::clipboard::copy_to_clipboard(&text).await {
                                                                Ok(()) => {
                                                                    toast_api.success(
                                                                        "Copied to clipboard".to_string(),
                                                                        ToastOptions::new().duration(Duration::from_secs(2)).permanent(false),
                                                                    );
                                                                }
                                                                Err(e) => {
                                                                    log::error!("Failed to copy event ID: {:?}", e);
                                                                    toast_api.error(
                                                                        "Failed to copy".to_string(),
                                                                        ToastOptions::new()
                                                                            .description("Could not access clipboard".to_string())
                                                                            .duration(Duration::from_secs(2))
                                                                            .permanent(false),
                                                                    );
                                                                }
                                                            }
                                                        });
                                                        is_menu_open.set(false);
                                                    },
                                                    if *is_copying.read() { "Copying..." } else { "Copy Event ID" }
                                                }
                                                if is_own {
                                                    button {
                                                        class: "w-full text-left px-4 py-2 hover:bg-accent transition-colors flex items-center gap-2 text-sm text-red-500",
                                                        disabled: *is_deleting.read(),
                                                        onclick: move |e: MouseEvent| {
                                                            e.stop_propagation();
                                                            show_delete_confirm.set(true);
                                                        },
                                                        if *is_deleting.read() { "Deleting..." } else { "Delete" }
                                                    }
                                                }
                                                if is_calendar {
                                                    if let UnifiedEvent::Calendar(ref cal_event) = evt_clone {
                                                        { rsx! {
                                                            div { class: "h-px bg-border my-1" }
                                                            button {
                                                                class: "w-full text-left px-4 py-2 hover:bg-accent transition-colors flex items-center gap-2 text-sm",
                                                                onclick: {
                                                                    let cal = cal_event.clone();
                                                                    move |e: MouseEvent| {
                                                                        e.stop_propagation();
                                                                        let ics_content = export_event_to_ics(&cal);
                                                                        let filename = format!(
                                                                            "{}.ics",
                                                                            cal.title.replace(" ", "_").replace("/", "-"),
                                                                        );
                                                                        if let Err(e) = download_ics(&filename, &ics_content) {
                                                                            log::error!("Failed to download event: {}", e);
                                                                            export_error.set(Some(format!("Failed to export: {}", e)));
                                                                        }
                                                                        is_menu_open.set(false);
                                                                    }
                                                                },
                                                                "Export to Calendar"
                                                            }
                                                        } }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if !*nostr_client::CLIENT_INITIALIZED.read() {
                ClientInitializing {}
            } else if *loading.read() {
                div { class: "animate-pulse",
                    div { class: "h-48 bg-muted" }
                    div { class: "p-4",
                        div { class: "h-8 bg-muted rounded w-3/4 mb-4" }
                        div { class: "h-4 bg-muted rounded w-1/2 mb-2" }
                        div { class: "h-4 bg-muted rounded w-1/3 mb-4" }
                        div { class: "h-20 bg-muted rounded mb-4" }
                        div { class: "h-12 bg-muted rounded" }
                    }
                }
            } else if let Some(err) = error.read().as_ref() {
                div { class: "p-8 text-center",
                    div { class: "text-4xl mb-4", "❌" }
                    h3 { class: "text-lg font-medium mb-2", "Event not found" }
                    p { class: "text-muted-foreground mb-4", "{err}" }
                    Link {
                        to: back_route.clone(),
                        class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg inline-block",
                        if from.as_deref() == Some("events") {
                            "Back to Events"
                        } else {
                            "Back to Calendar"
                        }
                    }
                }
            } else if let Some(evt) = event.read().as_ref() {
                div {
                    div { class: "relative",
                        if let Some(image_url) = evt.image() {
                            div { class: "h-48 sm:h-64 overflow-hidden",
                                img {
                                    src: "{image_url}",
                                    alt: "{evt.title()}",
                                    class: "w-full h-full object-cover",
                                }
                            }
                        }
                        {
                            let status = get_detail_event_status(evt);
                            let has_image = evt.image().is_some();
                            let badge_class = if has_image {
                                "absolute top-4 left-4"
                            } else {
                                "inline-block mb-3 ml-4 mt-4"
                            };
                            match status {
                                DetailEventStatus::Live => rsx! {
                                    div { class: "{badge_class} px-3 py-1.5 bg-red-500 text-white font-bold rounded animate-pulse",
                                        "LIVE NOW"
                                    }
                                },
                                DetailEventStatus::HappeningNow => rsx! {
                                    div { class: "{badge_class} px-3 py-1.5 bg-blue-500 text-white font-bold rounded", "HAPPENING NOW" }
                                },
                                DetailEventStatus::Upcoming => rsx! {
                                    div { class: "{badge_class} px-3 py-1.5 bg-blue-500 text-white font-bold rounded", "UPCOMING" }
                                },
                                DetailEventStatus::Ended => rsx! {
                                    div { class: "{badge_class} px-3 py-1.5 bg-gray-500 text-white font-bold rounded opacity-75",
                                        "ENDED"
                                    }
                                },
                                DetailEventStatus::None => rsx! {},
                            }
                        }
                    }
                    div { class: "p-4",
                        h1 { class: "text-2xl font-bold mb-4", "{evt.title()}" }
                        div { class: "flex items-center gap-3 text-muted-foreground mb-3",
                            svg {
                                class: "w-5 h-5 shrink-0",
                                xmlns: "http://www.w3.org/2000/svg",
                                fill: "none",
                                view_box: "0 0 24 24",
                                stroke: "currentColor",
                                stroke_width: "2",
                                path {
                                    stroke_linecap: "round",
                                    stroke_linejoin: "round",
                                    d: "M12 6v6h4.5m4.5 0a9 9 0 11-18 0 9 9 0 0118 0z",
                                }
                            }
                            div {
                                div { class: "font-medium text-foreground",
                                    "{format_event_datetime(evt)}"
                                }
                                if evt.is_all_day() {
                                    span { class: "text-sm", "All day event" }
                                }
                            }
                        }
                        if !evt.locations().is_empty() {
                            div { class: "mb-4",
                                for location in evt.locations().iter() {
                                    div { class: "flex items-center gap-3 text-muted-foreground mb-2",
                                        if is_online_location(location) {
                                            svg {
                                                class: "w-5 h-5 shrink-0 text-blue-500",
                                                xmlns: "http://www.w3.org/2000/svg",
                                                fill: "none",
                                                view_box: "0 0 24 24",
                                                stroke: "currentColor",
                                                stroke_width: "2",
                                                path {
                                                    stroke_linecap: "round",
                                                    stroke_linejoin: "round",
                                                    d: "M15 10l4.553-2.276A1 1 0 0121 8.618v6.764a1 1 0 01-1.447.894L15 14M5 18h8a2 2 0 002-2V8a2 2 0 00-2-2H5a2 2 0 00-2 2v8a2 2 0 002 2z",
                                                }
                                            }
                                        } else {
                                            svg {
                                                class: "w-5 h-5 shrink-0 text-green-500",
                                                xmlns: "http://www.w3.org/2000/svg",
                                                fill: "none",
                                                view_box: "0 0 24 24",
                                                stroke: "currentColor",
                                                stroke_width: "2",
                                                path {
                                                    stroke_linecap: "round",
                                                    stroke_linejoin: "round",
                                                    d: "M17.657 16.657L13.414 20.9a1.998 1.998 0 01-2.827 0l-4.244-4.243a8 8 0 1111.314 0z",
                                                }
                                                path {
                                                    stroke_linecap: "round",
                                                    stroke_linejoin: "round",
                                                    d: "M15 11a3 3 0 11-6 0 3 3 0 016 0z",
                                                }
                                            }
                                        }
                                        if location.starts_with("http") {
                                            a {
                                                href: "{location}",
                                                target: "_blank",
                                                rel: "noopener noreferrer",
                                                class: "text-primary hover:underline",
                                                "{location}"
                                            }
                                        } else {
                                            span { "{location}" }
                                        }
                                    }
                                }
                            }
                        }
                        {
                            let effective_join_url = evt
                                .join_url()
                                .map(|s| s.to_string())
                                .or_else(|| parent_space_url.read().clone());
                            // Only an absolute http(s) URL becomes a link.
                            if let Some(join_url) = effective_join_url
                                .as_deref()
                                .and_then(crate::utils::validation::safe_external_href)
                            {
                                rsx! {
                                    div { class: "mb-4",
                                        a {
                                            href: "{join_url}",
                                            target: "_blank",
                                            rel: "noopener noreferrer",
                                            class: "w-full flex items-center justify-center gap-2 px-4 py-3 bg-primary text-primary-foreground rounded-lg hover:bg-primary/90 transition font-medium",
                                            svg {
                                                class: "w-5 h-5",
                                                xmlns: "http://www.w3.org/2000/svg",
                                                fill: "none",
                                                view_box: "0 0 24 24",
                                                stroke: "currentColor",
                                                stroke_width: "2",
                                                path {
                                                    stroke_linecap: "round",
                                                    stroke_linejoin: "round",
                                                    d: "M15 10l4.553-2.276A1 1 0 0121 8.618v6.764a1 1 0 01-1.447.894L15 14M5 18h8a2 2 0 002-2V8a2 2 0 00-2-2H5a2 2 0 00-2 2v8a2 2 0 002 2z",
                                                }
                                            }
                                            "Join Meeting"
                                        }
                                    }
                                }
                            } else {
                                rsx! {}
                            }
                        }
                        if *rsvp_count.read() > 0 {
                            div { class: "flex items-center gap-2 text-muted-foreground mb-4",
                                svg {
                                    class: "w-5 h-5",
                                    xmlns: "http://www.w3.org/2000/svg",
                                    fill: "none",
                                    view_box: "0 0 24 24",
                                    stroke: "currentColor",
                                    stroke_width: "2",
                                    path {
                                        stroke_linecap: "round",
                                        stroke_linejoin: "round",
                                        d: "M17 20h5v-2a3 3 0 00-5.356-1.857M17 20H7m10 0v-2c0-.656-.126-1.283-.356-1.857M7 20H2v-2a3 3 0 015.356-1.857M7 20v-2c0-.656.126-1.283.356-1.857m0 0a5.002 5.002 0 019.288 0M15 7a3 3 0 11-6 0 3 3 0 016 0zm6 3a2 2 0 11-4 0 2 2 0 014 0zM7 10a2 2 0 11-4 0 2 2 0 014 0z",
                                    }
                                }
                                span { "{rsvp_count} attending" }
                            }
                        }
                        if !room_presence.read().is_empty() {
                            div { class: "mb-4",
                                div { class: "flex items-center gap-2 text-muted-foreground mb-2",
                                    svg {
                                        class: "w-5 h-5 text-green-500",
                                        xmlns: "http://www.w3.org/2000/svg",
                                        fill: "none",
                                        view_box: "0 0 24 24",
                                        stroke: "currentColor",
                                        stroke_width: "2",
                                        path {
                                            stroke_linecap: "round",
                                            stroke_linejoin: "round",
                                            d: "M5.636 18.364a9 9 0 010-12.728m12.728 0a9 9 0 010 12.728m-9.9-2.829a5 5 0 010-7.07m7.072 0a5 5 0 010 7.07M13 12a1 1 0 11-2 0 1 1 0 012 0z",
                                        }
                                    }
                                    span { class: "text-sm font-medium",
                                        "{room_presence.read().len()} in room now"
                                    }
                                }
                                div { class: "flex flex-wrap gap-2",
                                    for presence in room_presence.read().iter().take(10) {
                                        PresenceAvatar {
                                            key: "{presence.pubkey}",
                                            pubkey: presence.pubkey.clone(),
                                            hand_raised: presence.hand_raised,
                                        }
                                    }
                                    if room_presence.read().len() > 10 {
                                        div { class: "w-8 h-8 rounded-full bg-muted flex items-center justify-center text-xs font-medium",
                                            "+{room_presence.read().len() - 10}"
                                        }
                                    }
                                }
                            }
                        }
                        if !evt.hashtags().is_empty() {
                            div { class: "flex flex-wrap gap-2 mb-4",
                                for tag in evt.hashtags() {
                                    Link {
                                        to: Route::Events {},
                                        class: "px-3 py-1 text-sm bg-muted text-muted-foreground hover:bg-accent rounded-full transition",
                                        "#{tag}"
                                    }
                                }
                            }
                        }
                        hr { class: "my-4 border-border" }
                        if let Some(summary) = evt.summary() {
                            if !summary.is_empty() {
                                div { class: "mb-4",
                                    h3 { class: "text-sm font-medium text-muted-foreground mb-2",
                                        "About this event"
                                    }
                                    p { class: "text-foreground whitespace-pre-wrap",
                                        "{summary}"
                                    }
                                }
                            }
                        }
                        {
                            let content = evt.content();
                            if !content.is_empty() {
                                let rendered_content = crate::utils::markdown::render_markdown(content);
                                rsx! {
                                    div { class: "mb-4",
                                        h3 { class: "text-sm font-medium text-muted-foreground mb-2", "Details" }
                                        div {
                                            class: "prose prose-sm dark:prose-invert max-w-none",
                                            dangerous_inner_html: "{rendered_content}",
                                        }
                                    }
                                }
                            } else {
                                rsx! {}
                            }
                        }
                        div { class: "mb-6",
                            h3 { class: "text-sm font-medium text-muted-foreground mb-2",
                                "Organized by"
                            }
                            OrganizerCard { pubkey: evt.pubkey().to_string() }
                        }
                        if let UnifiedEvent::Calendar(_) = evt {
                            if auth_store::get_pubkey().is_some() {
                                div { class: "border-t border-border pt-4",
                                    h3 { class: "text-sm font-medium text-muted-foreground mb-3",
                                        "Your response"
                                    }
                                    div { class: "flex gap-2",
                                        button {
                                            class: if *rsvp_status.read() == Some(RsvpStatus::Accepted) { "flex-1 py-2 px-4 bg-green-600 text-white rounded-lg font-medium" } else { "flex-1 py-2 px-4 bg-muted hover:bg-green-600/20 text-foreground rounded-lg font-medium transition" },
                                            disabled: *rsvp_loading.read(),
                                            onclick: move |_| handle_rsvp(RsvpStatus::Accepted),
                                            if *rsvp_loading.read() {
                                                "..."
                                            } else {
                                                "Going"
                                            }
                                        }
                                        button {
                                            class: if *rsvp_status.read() == Some(RsvpStatus::Tentative) { "flex-1 py-2 px-4 bg-yellow-600 text-white rounded-lg font-medium" } else { "flex-1 py-2 px-4 bg-muted hover:bg-yellow-600/20 text-foreground rounded-lg font-medium transition" },
                                            disabled: *rsvp_loading.read(),
                                            onclick: move |_| handle_rsvp(RsvpStatus::Tentative),
                                            if *rsvp_loading.read() {
                                                "..."
                                            } else {
                                                "Maybe"
                                            }
                                        }
                                        button {
                                            class: if *rsvp_status.read() == Some(RsvpStatus::Declined) { "flex-1 py-2 px-4 bg-red-600 text-white rounded-lg font-medium" } else { "flex-1 py-2 px-4 bg-muted hover:bg-red-600/20 text-foreground rounded-lg font-medium transition" },
                                            disabled: *rsvp_loading.read(),
                                            onclick: move |_| handle_rsvp(RsvpStatus::Declined),
                                            if *rsvp_loading.read() {
                                                "..."
                                            } else {
                                                "Can't go"
                                            }
                                        }
                                    }
                                }
                            } else {
                                div { class: "border-t border-border pt-4 text-center",
                                    p { class: "text-muted-foreground mb-3",
                                        "Sign in to RSVP to this event"
                                    }
                                    Link {
                                        to: Route::Settings {},
                                        class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg inline-block",
                                        "Sign In"
                                    }
                                }
                            }
                        }
                        if let UnifiedEvent::Calendar(ref cal_event) = evt {
                            div { class: "border-t border-border pt-4 mt-4",
                                button {
                                    class: "w-full flex items-center justify-center gap-2 px-4 py-2 text-sm rounded-lg border border-border hover:bg-accent transition",
                                    onclick: {
                                        let cal_event = cal_event.clone();
                                        move |_| {
                                            let ics_content = export_event_to_ics(&cal_event);
                                            let filename = format!(
                                                "{}.ics",
                                                cal_event.title.replace(" ", "_").replace("/", "-"),
                                            );
                                            if let Err(e) = download_ics(&filename, &ics_content) {
                                                log::error!("Failed to download event: {}", e);
                                                export_error.set(Some(format!("Failed to export calendar event: {}", e)));
                                            }
                                        }
                                    },
                                    svg {
                                        class: "w-4 h-4",
                                        xmlns: "http://www.w3.org/2000/svg",
                                        fill: "none",
                                        view_box: "0 0 24 24",
                                        stroke: "currentColor",
                                        stroke_width: "2",
                                        path {
                                            stroke_linecap: "round",
                                            stroke_linejoin: "round",
                                            d: "M3 16.5v2.25A2.25 2.25 0 005.25 21h13.5A2.25 2.25 0 0021 18.75V16.5M16.5 12L12 16.5m0 0L7.5 12m4.5 4.5V3",
                                        }
                                    }
                                    "Export to Calendar"
                                }
                                if let Some(err) = export_error.read().as_ref() {
                                    div { class: "mt-2 px-3 py-2 bg-red-100 dark:bg-red-900 text-red-800 dark:text-red-200 rounded-lg text-sm",
                                        "{err}"
                                    }
                                }
                            }
                        }
                        if let UnifiedEvent::Calendar(_) = evt {
                            div { class: "border-t border-border pt-4 mt-4",
                                h3 { class: "text-sm font-medium text-muted-foreground mb-3 flex items-center gap-2",
                                    "Comments"
                                    span { class: "text-xs bg-muted px-2 py-0.5 rounded",
                                        "{comments.read().len()}"
                                    }
                                }
                                if auth_store::get_pubkey().is_some() {
                                    div { class: "mb-4",
                                        div { class: "flex gap-2",
                                            textarea {
                                                class: "flex-1 px-3 py-2 bg-muted rounded-lg border border-border focus:border-primary focus:outline-hidden text-sm resize-none",
                                                placeholder: "Add a comment...",
                                                rows: 2,
                                                value: "{comment_input}",
                                                oninput: move |e| comment_input.set(e.value()),
                                            }
                                            button {
                                                class: "px-4 py-2 bg-primary text-primary-foreground rounded-lg text-sm font-medium hover:bg-primary/90 transition disabled:opacity-50",
                                                disabled: *comment_posting.read() || comment_input.read().trim().is_empty(),
                                                onclick: handle_comment_submit,
                                                if *comment_posting.read() {
                                                    "..."
                                                } else {
                                                    "Post"
                                                }
                                            }
                                        }
                                    }
                                }
                                if let Some(err) = comment_error.read().as_ref() {
                                    div { class: "mb-3 p-3 bg-red-500/10 border border-red-500/20 rounded-lg text-red-500 text-sm",
                                        "{err}"
                                    }
                                }
                                if *comments_loading.read() {
                                    div { class: "text-center text-muted-foreground py-4",
                                        "Loading comments..."
                                    }
                                } else if comments.read().is_empty() {
                                    div { class: "text-center text-muted-foreground py-4 text-sm",
                                        "No comments yet. Be the first to comment!"
                                    }
                                } else {
                                    div { class: "space-y-3",
                                        for comment in comments.read().iter() {
                                            CommentCard {
                                                key: "{comment.event_id}",
                                                pubkey: comment.pubkey.clone(),
                                                content: comment.content.clone(),
                                                created_at: comment.created_at,
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if *show_delete_confirm.read() {
            ConfirmModal {
                title: "Delete Event?".to_string(),
                message: "This will publish a deletion request to your relays. There is no guarantee that all relays will honor this request or that the event will be permanently removed.".to_string(),
                confirm_text: Some("Delete".to_string()),
                cancel_text: Some("Cancel".to_string()),
                on_confirm: move |_| {
                    show_delete_confirm.set(false);
                    is_deleting.set(true);
                    let coord = event.read().as_ref().map(|e| e.coordinate().to_string());
                    let toast_api = toast;
                    let route = back_route.clone();
                    spawn(async move {
                        match coord {
                            Some(c) => {
                                match calendar_store::delete_calendar_event(&c).await {
                                    Ok(_) => {
                                        toast_api.success(
                                            "Deletion requested".to_string(),
                                            ToastOptions::new()
                                                .description(
                                                    "A deletion request has been sent to your relays",
                                                )
                                                .duration(Duration::from_secs(3))
                                                .permanent(false),
                                        );
                                        nav.push(route);
                                    }
                                    Err(e) => {
                                        toast_api.error(
                                            "Error".to_string(),
                                            ToastOptions::new()
                                                .description(format!("Failed to delete: {e}"))
                                                .duration(Duration::from_secs(3))
                                                .permanent(false),
                                        );
                                    }
                                }
                            }
                            None => {
                                toast_api.error(
                                    "Error".to_string(),
                                    ToastOptions::new()
                                        .description("Event data not available")
                                        .duration(Duration::from_secs(3))
                                        .permanent(false),
                                );
                            }
                        }
                        is_deleting.set(false);
                    });
                },
                on_cancel: move |_| {
                    show_delete_confirm.set(false);
                },
            }
        }
    }
}
/// Comment card component
#[component]
fn CommentCard(pubkey: String, content: String, created_at: u64) -> Element {
    let profile = profiles::get_cached_profile(&pubkey);
    let display_name = profile
        .as_ref()
        .and_then(|p| p.resolved_name())
        .unwrap_or_else(|| truncate_pubkey(&pubkey));
    let avatar = profile.as_ref().and_then(|p| p.picture.as_deref());
    let time_ago = {
        let now = crate::platform::timestamp::now_secs();
        let diff = now.saturating_sub(created_at);
        if diff < 60 {
            "just now".to_string()
        } else if diff < 3600 {
            format!("{}m ago", diff / 60)
        } else if diff < 86400 {
            format!("{}h ago", diff / 3600)
        } else {
            format!("{}d ago", diff / 86400)
        }
    };
    rsx! {
        div { class: "p-3 bg-muted/50 rounded-lg",
            div { class: "flex items-center gap-2 mb-2",
                if let Some(url) = avatar {
                    img {
                        src: "{url}",
                        alt: "{display_name}",
                        class: "w-6 h-6 rounded-full object-cover",
                    }
                } else {
                    div { class: "w-6 h-6 rounded-full bg-primary/20 flex items-center justify-center",
                        span { class: "text-xs font-bold text-primary",
                            "{display_name.chars().next().unwrap_or('?')}"
                        }
                    }
                }
                Link {
                    to: Route::Profile {
                        pubkey: crate::utils::nips::nip19_urls::profile_route_id(&pubkey),
                    },
                    class: "font-medium text-sm hover:underline",
                    "{display_name}"
                }
                span { class: "text-xs text-muted-foreground", "{time_ago}" }
            }
            p { class: "text-sm whitespace-pre-wrap", "{ammonia::clean(&content)}" }
        }
    }
}
/// Organizer card component
#[component]
fn OrganizerCard(pubkey: String) -> Element {
    let profile = profiles::get_cached_profile(&pubkey);
    let display_name = profile
        .as_ref()
        .and_then(|p| p.resolved_name())
        .unwrap_or_else(|| "Anonymous".to_string());
    let avatar = profile.as_ref().and_then(|p| p.picture.as_deref());
    let npub = nostr::key::PublicKey::from_hex(&pubkey)
        .ok()
        .and_then(|pk| nostr::nips::nip19::ToBech32::to_bech32(&pk).ok())
        .map(|s| format!("{}...{}", &s[..12], &s[s.len() - 8..]))
        .unwrap_or_else(|| truncate_pubkey(&pubkey));
    rsx! {
        Link {
            to: Route::Profile {
                pubkey: crate::utils::nips::nip19_urls::profile_route_id(&pubkey),
            },
            class: "flex items-center gap-3 p-3 bg-muted rounded-lg hover:bg-accent transition",
            if let Some(url) = avatar {
                img {
                    src: "{url}",
                    alt: "{display_name}",
                    class: "w-10 h-10 rounded-full object-cover",
                }
            } else {
                div { class: "w-10 h-10 rounded-full bg-primary/20 flex items-center justify-center",
                    span { class: "text-lg font-bold text-primary",
                        "{display_name.chars().next().unwrap_or('?')}"
                    }
                }
            }
            div { class: "flex-1 min-w-0",
                div { class: "font-medium truncate", "{display_name}" }
                div { class: "text-sm text-muted-foreground truncate", "{npub}" }
            }
            svg {
                class: "w-5 h-5 text-muted-foreground",
                xmlns: "http://www.w3.org/2000/svg",
                fill: "none",
                view_box: "0 0 24 24",
                stroke: "currentColor",
                stroke_width: "2",
                path {
                    stroke_linecap: "round",
                    stroke_linejoin: "round",
                    d: "M9 5l7 7-7 7",
                }
            }
        }
    }
}
/// Format event datetime for display
#[cfg(feature = "web")]
fn format_event_datetime(event: &UnifiedEvent) -> String {
    let ts = event.start_timestamp();
    if ts == 0 {
        return "Date TBD".to_string();
    }
    let date = js_sys::Date::new(&(ts as f64 * 1000.0).into());
    let month_names = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let weekday_names = [
        "Sunday",
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
    ];
    let weekday = date.get_day() as usize;
    let month = date.get_month() as usize;
    let day = date.get_date();
    let year = date.get_full_year();
    let weekday_str = weekday_names.get(weekday).unwrap_or(&"");
    let month_str = month_names.get(month).unwrap_or(&"");
    if event.is_all_day() {
        format!("{}, {} {}, {}", weekday_str, month_str, day, year)
    } else {
        let hours = date.get_hours();
        let minutes = date.get_minutes();
        let am_pm = if hours >= 12 { "PM" } else { "AM" };
        let hour_12 = if hours == 0 {
            12
        } else if hours > 12 {
            hours - 12
        } else {
            hours
        };
        format!(
            "{}, {} {}, {} at {}:{:02} {}",
            weekday_str, month_str, day, year, hour_12, minutes, am_pm,
        )
    }
}

#[cfg(not(feature = "web"))]
fn format_event_datetime(event: &UnifiedEvent) -> String {
    let ts = event.start_timestamp();
    if ts == 0 {
        return "Date TBD".to_string();
    }
    const MAX_TIMESTAMP: u64 = 253_402_300_799;
    let secs = ts.min(MAX_TIMESTAMP);
    let days = secs / 86400;
    let remaining = secs % 86400;
    let hours = remaining / 3600;
    let minutes = (remaining % 3600) / 60;
    let mut y = 1970u64;
    let mut d = days;
    loop {
        let days_in_year = if y.is_multiple_of(4) && (!y.is_multiple_of(100) || y.is_multiple_of(400)) {
            366
        } else {
            365
        };
        if d < days_in_year {
            break;
        }
        d -= days_in_year;
        y += 1;
    }
    let leap = y.is_multiple_of(4) && (!y.is_multiple_of(100) || y.is_multiple_of(400));
    let days_in_months: [u64; 12] = [
        31,
        if leap { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let month_names = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let mut m = 0usize;
    for dim in &days_in_months {
        if d < *dim {
            break;
        }
        d -= dim;
        m += 1;
    }
    if event.is_all_day() {
        format!("{} {}, {}", month_names[m], d + 1, y)
    } else {
        let am_pm = if hours >= 12 { "PM" } else { "AM" };
        let hour_12 = if hours == 0 {
            12
        } else if hours > 12 {
            hours - 12
        } else {
            hours
        };
        format!(
            "{} {}, {} at {}:{:02} {} UTC",
            month_names[m],
            d + 1,
            y,
            hour_12,
            minutes,
            am_pm
        )
    }
}

/// Presence avatar component for room presence display
#[component]
fn PresenceAvatar(pubkey: String, hand_raised: bool) -> Element {
    let profile = profiles::get_cached_profile(&pubkey);
    let display_name = profile
        .as_ref()
        .and_then(|p| p.resolved_name())
        .unwrap_or_else(|| "?".to_string());
    let avatar = profile.as_ref().and_then(|p| p.picture.as_deref());
    rsx! {
        Link {
            to: Route::Profile {
                pubkey: crate::utils::nips::nip19_urls::profile_route_id(&pubkey),
            },
            class: "relative group",
            title: "{display_name}",
            if let Some(url) = avatar {
                img {
                    src: "{url}",
                    alt: "{display_name}",
                    class: "w-8 h-8 rounded-full object-cover ring-2 ring-green-500/50",
                }
            } else {
                div { class: "w-8 h-8 rounded-full bg-primary/20 flex items-center justify-center ring-2 ring-green-500/50",
                    span { class: "text-xs font-bold text-primary",
                        "{display_name.chars().next().unwrap_or('?')}"
                    }
                }
            }
            if hand_raised {
                div {
                    class: "absolute -top-1 -right-1 w-4 h-4 bg-yellow-500 rounded-full flex items-center justify-center text-xs",
                    title: "Hand raised",
                    "✋"
                }
            }
            div { class: "absolute bottom-0 right-0 w-2.5 h-2.5 bg-green-500 rounded-full border-2 border-background" }
        }
    }
}
/// Event status for display badges
#[derive(Clone, Copy, Debug, PartialEq)]
enum DetailEventStatus {
    Live,
    HappeningNow,
    Upcoming,
    Ended,
    None,
}
/// Determine event status badge to display for detail page
fn get_detail_event_status(event: &UnifiedEvent) -> DetailEventStatus {
    if event.is_live() {
        return DetailEventStatus::Live;
    }
    let now_secs = crate::platform::timestamp::now_secs();
    let start_ts = event.start_timestamp();
    if start_ts == 0 {
        return DetailEventStatus::None;
    }
    if event.is_calendar_event() {
        let end_ts = event.end_timestamp().unwrap_or_else(|| {
            if event.is_all_day() {
                start_ts + 86400
            } else {
                start_ts
            }
        });
        if end_ts <= now_secs {
            DetailEventStatus::Ended
        } else if start_ts > now_secs {
            DetailEventStatus::Upcoming
        } else {
            DetailEventStatus::HappeningNow
        }
    } else {
        DetailEventStatus::None
    }
}
