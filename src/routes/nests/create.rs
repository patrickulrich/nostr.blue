use crate::components::composer::{
    ComposerCard, ComposerField, ComposerSegmentedControl, ComposerShell, ComposerTagChips,
    ComposerWidth, NostrOptionsCaps, NostrOptionsState, NostrPublishOptionsBar, SegmentedOption,
};
use crate::components::icons::{SettingsIcon, TrashIcon};
use crate::components::{ConfirmModal, MediaUploader};
use crate::hooks::{calculate_multi_hash, use_stale_guard, use_unsaved_changes};
use crate::routes::Route;
use crate::stores::auth_store;
use crate::stores::create_menu_store::CreateAction;
use crate::stores::nostr_client::{self, CLIENT_INITIALIZED, HAS_SIGNER};
use crate::utils::nips::nip19::parse_naddr;
use crate::utils::nips::nip53::{
    add_meeting_space_optional_tags, build_meeting_space_tags, parse_meeting_space,
    parse_nests_servers, rebuild_meeting_space_tags, MeetingSpace, NestsServer, RoomStatus,
};
use dioxus::prelude::*;
use nostr_sdk::prelude::*;

#[component]
pub fn NestCreate(naddr: Option<String>) -> Element {
    let nav = navigator();
    let mut room_name = use_signal(String::new);
    let mut summary = use_signal(String::new);
    let mut image_url = use_signal(String::new);
    let mut hashtags = use_signal(Vec::<String>::new);
    let mut user_servers = use_signal(Vec::<NestsServer>::new);
    let mut selected_server_idx = use_signal(|| 0usize);
    let nostr_options = use_signal(NostrOptionsState::default);
    let mut is_live_now = use_signal(|| true);
    let mut is_submitting = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut edit_d_tag = use_signal(|| None::<String>);
    let mut is_edit_mode = use_signal(|| false);
    let mut loading_edit = use_signal(|| false);
    let mut edit_meeting_space = use_signal(|| None::<MeetingSpace>);
    let mut show_close_confirm = use_signal(|| false);
    let mut show_seed_dialog = use_signal(|| false);
    let mut scheduled_start = use_signal(String::new);

    let content_hash = use_memo(move || {
        let joined_tags = hashtags.read().join(",");
        calculate_multi_hash(&[
            &room_name.read(),
            &summary.read(),
            &image_url.read(),
            &joined_tags,
            if *is_live_now.read() {
                "live"
            } else {
                "scheduled"
            },
            &scheduled_start.read(),
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);

    let edit_fetch_guard = use_stale_guard();
    let seed_check_guard = use_stale_guard();

    use_effect(use_reactive((&naddr,), move |(naddr,)| {
        let client_ready = *CLIENT_INITIALIZED.read();
        let has_signer = *HAS_SIGNER.read();
        let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        if !client_ready || (has_signer && !relays_applied) {
            return;
        }
        if let Some(ref naddr_str) = naddr {
            let naddr_str = naddr_str.clone();
            let stamp = edit_fetch_guard.bump();
            is_edit_mode.set(true);
            loading_edit.set(true);
            spawn(async move {
                let parsed = match parse_naddr(&naddr_str) {
                    Ok(p) => p,
                    Err(e) => {
                        if !edit_fetch_guard.is_stale(stamp) {
                            error.set(Some(format!("Invalid room address: {}", e)));
                            loading_edit.set(false);
                        }
                        return;
                    }
                };
                match nostr_client::fetch_event_by_coordinate_with_relays(
                    parsed.kind,
                    parsed.pubkey.clone(),
                    parsed.identifier,
                    parsed.relay_hints,
                )
                .await
                {
                    Ok(Some(event)) => {
                        if edit_fetch_guard.is_stale(stamp) {
                            return;
                        }
                        match parse_meeting_space(&event) {
                            Ok(ms) => {
                                let my_pk = auth_store::get_pubkey();
                                if !my_pk.as_deref().is_some_and(|pk| ms.is_host(pk)) {
                                    error.set(Some(
                                        "You can only edit your own rooms".to_string(),
                                    ));
                                    loading_edit.set(false);
                                    return;
                                }
                                room_name.set(ms.room_name.clone());
                                summary.set(ms.summary.clone().unwrap_or_default());
                                image_url.set(ms.image.clone().unwrap_or_default());
                                hashtags.set(ms.hashtags.clone());
                                is_live_now.set(matches!(
                                    ms.status,
                                    RoomStatus::Open | RoomStatus::Private
                                ));
                                if let Some(starts) = ms.starts {
                                    scheduled_start.set(unix_to_datetime_local(starts));
                                }
                                edit_d_tag.set(Some(ms.d_tag.clone()));
                                edit_meeting_space.set(Some(ms));
                                unsaved.mark_saved(*content_hash.read());
                                loading_edit.set(false);
                            }
                            Err(e) => {
                                error.set(Some(format!("Failed to parse room: {}", e)));
                                loading_edit.set(false);
                            }
                        }
                    }
                    Ok(None) => {
                        if !edit_fetch_guard.is_stale(stamp) {
                            error.set(Some("Room not found".to_string()));
                            loading_edit.set(false);
                        }
                    }
                    Err(e) => {
                        if !edit_fetch_guard.is_stale(stamp) {
                            error.set(Some(format!("Failed to load room: {}", e)));
                            loading_edit.set(false);
                        }
                    }
                }
            });
        }
    }));

    // First-run server seed check. When creating (not editing) and
    // the user has no kind 10112 server list, offer to seed with the public
    // nostrnests.com defaults.
    use_effect(move || {
        let ready = *CLIENT_INITIALIZED.read()
            && *HAS_SIGNER.read()
            && *crate::stores::relay::USER_RELAYS_APPLIED.read();
        if !ready || *is_edit_mode.read() {
            return;
        }
        let Some(pk_hex) = auth_store::get_pubkey() else { return };
        let Ok(author) = PublicKey::from_hex(&pk_hex) else { return };
        let stamp = seed_check_guard.bump();
        spawn(async move {
            let filter = nostr::filter::Filter::new()
                .kind(Kind::Custom(10112))
                .author(author)
                .limit(1);
            let parsed_servers = match nostr_client::fetch_events_aggregated(
                filter,
                std::time::Duration::from_secs(3),
            )
            .await
            {
                Ok(events) => events
                    .iter()
                    .max_by_key(|e| e.created_at)
                    .map(parse_nests_servers)
                    .unwrap_or_default(),
                Err(_) => Vec::new(),
            };
            if !seed_check_guard.is_stale(stamp) {
                if parsed_servers.is_empty() {
                    show_seed_dialog.set(true);
                } else {
                    user_servers.set(parsed_servers);
                }
            }
        });
    });

    let handle_seed_confirm = move |_| {
        show_seed_dialog.set(false);
        spawn(async move {
            let seeded = crate::utils::nips::nip53::NestsServer {
                relay_url: "https://moq.nostrnests.com:4443".to_string(),
                auth_url: "https://moq-auth.nostrnests.com".to_string(),
            };
            let tags = crate::utils::nips::nip53::build_nests_servers_tags(std::slice::from_ref(
                &seeded,
            ));
            let builder = EventBuilder::new(Kind::Custom(10112), "").tags(tags);
            if let Ok(event) =
                crate::stores::publish_queue::signing::sign_event_builder(builder).await
            {
                let _ = crate::stores::publish_queue::enqueue(
                    event,
                    crate::stores::publish_queue::types::QueueEventType::Other(
                        "nest-servers".to_string(),
                    ),
                    None,
                    std::collections::HashMap::new(),
                )
                .await;
                user_servers.set(vec![seeded]);
                selected_server_idx.set(0);
            }
        });
    };

    let is_edit = *is_edit_mode.read();

    let handle_submit = use_callback(move |_: ()| {
        if *is_submitting.read() {
            return;
        }
        let name_val = room_name.read().clone();
        if name_val.trim().is_empty() {
            error.set(Some("Room name is required".to_string()));
            return;
        }
        is_submitting.set(true);
        error.set(None);
        let summary_val = summary.read().clone();
        let image_val = image_url.read().clone();
        let hashtags_val = hashtags.read().clone();
        let servers_snap = user_servers.read().clone();
        let server_idx = *selected_server_idx.read();
        let pub_opts = nostr_options.read().to_publish_options();
        let live_now = *is_live_now.read();
        let scheduled_start_val = scheduled_start.read().clone();
        let edit_d = edit_d_tag.read().clone();
        let is_edit_now = *is_edit_mode.read();
        let existing_ms = edit_meeting_space.read().clone();
        spawn(async move {
            let pubkey = match auth_store::get_pubkey() {
                Some(pk) => pk,
                None => {
                    error.set(Some("No active account".to_string()));
                    is_submitting.set(false);
                    return;
                }
            };
            let d_tag = edit_d.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            // EGG-08: scheduled rooms carry `status=planned` + a required
            // `starts` unix timestamp. A planned room without `starts` is
            // un-renderable per spec (and is sorted to the bottom of
            // the SCHEDULED bucket with no time shown).
            // Status preservation on edit: a Private room must not silently
            // become a public live room because the host fixed a typo, and a
            // Closed room must stay closed unless the host explicitly goes
            // live (or re-schedules) again.
            let prev_status = existing_ms.as_ref().map(|ms| ms.status);
            let (status, starts_secs) = if live_now {
                match prev_status {
                    Some(RoomStatus::Private) => (RoomStatus::Private, None),
                    _ => (RoomStatus::Open, None),
                }
            } else if prev_status == Some(RoomStatus::Closed) {
                // Metadata-only edit of a closed room: keep it closed; no
                // `starts` is required to fix a title or summary.
                (RoomStatus::Closed, None)
            } else {
                match datetime_local_to_unix(&scheduled_start_val) {
                    Some(ts) => {
                        // EGG-08: the future check guards new/edited
                        // schedules only — a host editing unrelated metadata
                        // of a planned room whose start already passed must
                        // still be able to save. Compare at minute
                        // resolution: the datetime-local round-trip
                        // (unix → HH:MM → unix) truncates seconds.
                        let starts_unchanged = existing_ms
                            .as_ref()
                            .and_then(|ms| ms.starts)
                            .map(|prev| prev / 60 == ts / 60)
                            .unwrap_or(false);
                        if ts <= crate::platform::timestamp::now_secs() && !starts_unchanged {
                            error.set(Some(
                                "Scheduled start time must be in the future".to_string(),
                            ));
                            is_submitting.set(false);
                            return;
                        }
                        (RoomStatus::Planned, Some(ts))
                    }
                    None => {
                        error.set(Some(
                            "Please pick a valid start date and time".to_string(),
                        ));
                        is_submitting.set(false);
                        return;
                    }
                }
            };
            let (tags, publish_relays) = if let Some(ref ms) = existing_ms {
                let mut rebuilt = rebuild_meeting_space_tags(ms, status);
                let title_idx = rebuilt.iter().position(|t| {
                    t.as_slice().first().map(|s| s.as_str()) == Some("title")
                });
                if let Some(idx) = title_idx {
                    rebuilt[idx] = Tag::custom("title", [name_val.trim()]);
                } else {
                    rebuilt.push(Tag::custom("title", [name_val.trim()]));
                }
                let summary_idx = rebuilt.iter().position(|t| {
                    t.as_slice().first().map(|s| s.as_str()) == Some("summary")
                });
                match (summary_idx, summary_val.trim().is_empty()) {
                    (Some(idx), true) => {
                        rebuilt.remove(idx);
                    }
                    (Some(idx), false) => {
                        rebuilt[idx] = Tag::custom("summary", [summary_val.trim()]);
                    }
                    (None, false) => {
                        rebuilt.push(Tag::custom("summary", [summary_val.trim()]));
                    }
                    (None, true) => {}
                }
                let image_idx = rebuilt.iter().position(|t| {
                    t.as_slice().first().map(|s| s.as_str()) == Some("image")
                });
                match (image_idx, image_val.trim().is_empty()) {
                    (Some(idx), true) => {
                        rebuilt.remove(idx);
                    }
                    (Some(idx), false) => {
                        rebuilt[idx] = Tag::custom("image", [image_val.trim()]);
                    }
                    (None, false) => {
                        rebuilt.push(Tag::custom("image", [image_val.trim()]));
                    }
                    (None, true) => {}
                }
                let starts_idx = rebuilt.iter().position(|t| {
                    t.as_slice().first().map(|s| s.as_str()) == Some("starts")
                });
                match (starts_idx, starts_secs) {
                    (Some(idx), Some(ts)) => {
                        rebuilt[idx] = Tag::custom("starts", [ts.to_string()]);
                    }
                    (Some(idx), None) => {
                        rebuilt.remove(idx);
                    }
                    (None, Some(ts)) => {
                        rebuilt.push(Tag::custom("starts", [ts.to_string()]));
                    }
                    (None, None) => {}
                }
                // Replace `#t` hashtag tags cleanly with the editor chips.
                rebuilt.retain(|t| t.as_slice().first().map(|s| s.as_str()) != Some("t"));
                for tag in &hashtags_val {
                    let clean = tag.trim().trim_start_matches('#').to_lowercase();
                    if !clean.is_empty() {
                        rebuilt.push(Tag::custom("t", [clean]));
                    }
                }
                for opt_tag in pub_opts.to_nostr_tags() {
                    rebuilt.push(opt_tag);
                }
                (rebuilt, ms.relays.clone())
            } else {
                let (auth_url, streaming_url) = {
                    let default_auth = "https://moq-auth.nostrnests.com".to_string();
                    let default_streaming = "https://moq.nostrnests.com:4443".to_string();
                    if let Some(chosen) = servers_snap.get(server_idx).or_else(|| servers_snap.first()) {
                        (chosen.auth_url.clone(), Some(chosen.relay_url.clone()))
                    } else {
                        (default_auth, Some(default_streaming))
                    }
                };
                let room_relays: Vec<String> = {
                    let metadata = crate::stores::relay::nip65::USER_RELAY_METADATA.peek();
                    let mut urls: Vec<String> = metadata
                        .as_ref()
                        .map(|m| {
                            m.relays
                                .iter()
                                .filter(|r| r.write && r.url.starts_with("wss://"))
                                .map(|r| r.url.trim_end_matches('/').to_string())
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    if urls.is_empty() {
                        urls = crate::stores::relay::DEFAULT_RELAYS
                            .iter()
                            .map(|s| s.to_string())
                            .collect();
                    }
                    let mut seen = std::collections::HashSet::new();
                    urls.retain(|u| seen.insert(u.clone()));
                    urls.truncate(5);
                    urls
                };
                let mut tags = build_meeting_space_tags(
                    &d_tag,
                    &name_val,
                    status,
                    &auth_url,
                    &pubkey,
                );
                add_meeting_space_optional_tags(
                    &mut tags,
                    streaming_url.as_deref(),
                    if summary_val.trim().is_empty() {
                        None
                    } else {
                        Some(summary_val.trim())
                    },
                    if image_val.trim().is_empty() {
                        None
                    } else {
                        Some(image_val.trim())
                    },
                    starts_secs,
                    None,
                    &room_relays,
                );
                for tag in &hashtags_val {
                    let clean = tag.trim().trim_start_matches('#').to_lowercase();
                    if !clean.is_empty() {
                        tags.push(Tag::custom("t", [clean]));
                    }
                }
                for opt_tag in pub_opts.to_nostr_tags() {
                    tags.push(opt_tag);
                }
                (tags, room_relays)
            };
            let mut builder = EventBuilder::new(Kind::Custom(30312), "").tags(tags);
            if let Some(ref ms) = existing_ms {
                builder = builder.custom_created_at(
                    nostrblue_protocol::event::next_monotonic_created_at(
                        ms.created_at,
                        crate::platform::timestamp::now_secs(),
                    ),
                );
            }
            match crate::stores::publish_queue::enqueue_builder_to_relays_and_outbox(
                builder,
                crate::stores::publish_queue::types::QueueEventType::Other("nest".to_string()),
                &publish_relays,
            )
            .await
            {
                Ok(event) => {
                    unsaved.mark_saved(*content_hash.read());
                    let pk = event.pubkey.to_hex();
                    let coord = Coordinate::new(Kind::Custom(30312), event.pubkey)
                        .identifier(&d_tag);
                    let relay_hints: Vec<RelayUrl> = publish_relays
                        .iter()
                        .filter_map(|u| RelayUrl::parse(u).ok())
                        .take(3)
                        .collect();
                    let naddr_str = Nip19Coordinate::new(coord, relay_hints)
                        .to_bech32()
                        .unwrap_or_else(|_| format!("30312:{}:{}", pk, d_tag));
                    if pub_opts.promote_to_feed && !is_edit_now {
                        let announce_text = format!(
                            "Hosting a live audio Nest: {}\n\nnostr:{}",
                            name_val.trim(),
                            naddr_str
                        );
                        let announce_builder = EventBuilder::new(Kind::TextNote, announce_text)
                            .tags(vec![Tag::custom("q", [format!("30312:{}:{}", pk, d_tag)])]);
                        let _ = crate::stores::publish_queue::enqueue_builder(
                            announce_builder,
                            crate::stores::publish_queue::types::QueueEventType::Note,
                        )
                        .await;
                    }
                    nav.push(Route::AddressViewer { address: naddr_str });
                }
                Err(e) => {
                    log::error!("Failed to publish nest event: {}", e);
                    error.set(Some(format!(
                        "Failed to {} room: {}",
                        if is_edit_now { "update" } else { "create" },
                        e
                    )));
                    is_submitting.set(false);
                }
            }
        });
    });

    let handle_close_room = {
        let existing_ms = edit_meeting_space.read().clone();
        let nav = navigator();
        move |_| {
            show_close_confirm.set(false);
            let ms = match existing_ms {
                Some(ref ms) => ms.clone(),
                None => return,
            };
            spawn(async move {
                let tags = rebuild_meeting_space_tags(&ms, RoomStatus::Closed);
                let ts = nostrblue_protocol::event::next_monotonic_created_at(
                    ms.created_at,
                    crate::platform::timestamp::now_secs(),
                );
                let builder = EventBuilder::new(Kind::Custom(30312), "")
                    .tags(tags)
                    .custom_created_at(ts);
                match crate::stores::publish_queue::enqueue_builder_to_relays_and_outbox(
                    builder,
                    crate::stores::publish_queue::types::QueueEventType::Other("nest".to_string()),
                    &ms.relays,
                )
                .await
                {
                    Ok(_) => {
                        unsaved.mark_saved(*content_hash.read());
                        nav.push(Route::NestsHome {});
                    }
                    Err(e) => {
                        log::error!("Failed to close room: {}", e);
                    }
                }
            });
        }
    };

    let page_title = if is_edit { "Edit Nest" } else { "Create Nest" };
    let is_editing_closed = is_edit
        && edit_meeting_space
            .read()
            .as_ref()
            .is_some_and(|ms| ms.status == RoomStatus::Closed);
    let can_close = is_edit
        && edit_meeting_space
            .read()
            .as_ref()
            .map(|ms| ms.status != RoomStatus::Closed)
            .unwrap_or(false);
    let can_submit = !*is_submitting.read()
        && !*loading_edit.read()
        && !room_name.read().trim().is_empty()
        && (*is_live_now.read() || is_editing_closed || !scheduled_start.read().trim().is_empty());
    let submit_label = if is_edit {
        "Save Changes".to_string()
    } else if *is_live_now.read() {
        "Go Live".to_string()
    } else {
        "Schedule Room".to_string()
    };
    let submitting_label = if is_edit {
        "Saving…".to_string()
    } else {
        "Creating…".to_string()
    };
    let back_route = if is_edit {
        if let Some(ref n) = naddr {
            Route::AddressViewer { address: n.clone() }
        } else {
            Route::NestsHome {}
        }
    } else {
        Route::NestsHome {}
    };

    rsx! {
        ComposerShell {
            action: Some(CreateAction::Nest),
            title: page_title.to_string(),
            subtitle: Some("NIP-53 Kind 30312 · Live audio space".to_string()),
            width: ComposerWidth::Compact,
            back_route: Some(back_route),
            submit_label,
            submitting_label,
            can_submit,
            is_submitting: *is_submitting.read(),
            on_submit: handle_submit,
            error: error.read().clone(),
            on_dismiss_error: move |_| error.set(None),
            has_unsaved_changes: *unsaved.is_dirty.read(),

            if *loading_edit.read() {
                ComposerCard {
                    div { class: "flex items-center justify-center py-10",
                        div { class: "animate-pulse text-sm text-muted-foreground", "Loading room…" }
                    }
                }
            } else {
                form {
                    class: "space-y-5",
                    onsubmit: move |e| {
                        e.prevent_default();
                        handle_submit.call(());
                    },
                    ComposerCard {
                        title: Some("Room Details".to_string()),
                        ComposerField { label: "Room Name".to_string(), required: true,
                            input {
                                id: "room-name",
                                r#type: "text",
                                class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                placeholder: "e.g., Friday Hangout",
                                value: "{room_name}",
                                oninput: move |e| room_name.set(e.value()),
                            }
                        }
                        ComposerField { label: "Summary".to_string(),
                            textarea {
                                id: "summary",
                                class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 min-h-[90px] resize-y",
                                placeholder: "What's this room about?",
                                value: "{summary}",
                                oninput: move |e| summary.set(e.value()),
                            }
                        }
                        ComposerField { label: "Topics".to_string(),
                            ComposerTagChips {
                                tags: hashtags,
                                placeholder: "Add topics (nostr, bitcoin, music)…".to_string(),
                                suggestions: vec![
                                    "nostr".to_string(),
                                    "bitcoin".to_string(),
                                    "music".to_string(),
                                    "tech".to_string(),
                                    "community".to_string(),
                                ],
                            }
                        }
                        ComposerField { label: "Cover Image".to_string(),
                            div { class: "space-y-2.5",
                                if !image_url.read().trim().is_empty() {
                                    div { class: "relative rounded-xl overflow-hidden border border-border aspect-[3/1]",
                                        img {
                                            src: "{image_url.read()}",
                                            class: "w-full h-full object-cover",
                                        }
                                        button {
                                            r#type: "button",
                                            aria_label: "Remove cover image",
                                            class: "absolute top-2 right-2 p-1.5 rounded-full bg-background/85 backdrop-blur-sm hover:bg-background text-foreground transition cursor-pointer",
                                            onclick: move |_| image_url.set(String::new()),
                                            TrashIcon { class: "w-4 h-4".to_string() }
                                        }
                                    }
                                }
                                input {
                                    id: "image-url",
                                    r#type: "url",
                                    class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                    placeholder: "https://example.com/cover.jpg or upload below",
                                    value: "{image_url}",
                                    oninput: move |e| image_url.set(e.value()),
                                }
                                MediaUploader {
                                    button_label: "Upload Cover to Blossom".to_string(),
                                    accept: "image/*",
                                    on_upload: move |url: String| image_url.set(url),
                                }
                            }
                        }
                    }

                    if !is_edit {
                        ComposerCard {
                            title: Some("Audio Server".to_string()),
                            div { class: "space-y-2.5",
                                if user_servers.read().is_empty() {
                                    div { class: "flex items-center justify-between gap-2 p-3 rounded-xl bg-muted/40 border border-border/60 text-xs",
                                        div { class: "min-w-0",
                                            p { class: "font-medium text-foreground truncate", "Public Default (nostrnests.com)" }
                                            p { class: "text-muted-foreground font-mono truncate", "https://moq.nostrnests.com:4443" }
                                        }
                                        Link {
                                            to: Route::NestServers {},
                                            class: "inline-flex items-center gap-1 text-primary hover:underline font-medium shrink-0",
                                            SettingsIcon { class: "w-3.5 h-3.5".to_string() }
                                            "Manage"
                                        }
                                    }
                                } else {
                                    div { class: "flex items-center gap-2",
                                        select {
                                            class: "flex-1 px-3 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                            value: "{selected_server_idx.read()}",
                                            onchange: move |e: dioxus::prelude::Event<FormData>| {
                                                if let Ok(idx) = e.value().parse::<usize>() {
                                                    selected_server_idx.set(idx);
                                                }
                                            },
                                            for (idx, srv) in user_servers.read().iter().enumerate() {
                                                option {
                                                    key: "srv-{idx}",
                                                    value: "{idx}",
                                                    "{srv.relay_url}"
                                                }
                                            }
                                        }
                                        Link {
                                            to: Route::NestServers {},
                                            class: "px-3 py-2.5 rounded-xl border border-border hover:bg-accent text-xs font-medium inline-flex items-center gap-1 shrink-0",
                                            SettingsIcon { class: "w-3.5 h-3.5".to_string() }
                                            "Servers"
                                        }
                                    }
                                }
                            }
                        }
                    }

                    NostrPublishOptionsBar {
                        state: nostr_options,
                        caps: NostrOptionsCaps::LONGFORM,
                        event_kind: 30312,
                    }

                    ComposerCard {
                        title: Some("Schedule".to_string()),
                        div { class: "space-y-3",
                            ComposerSegmentedControl {
                                options: vec![
                                    SegmentedOption::new("live", "Live Now"),
                                    SegmentedOption::new("scheduled", "Scheduled"),
                                ],
                                value: if *is_live_now.read() {
                                    "live".to_string()
                                } else {
                                    "scheduled".to_string()
                                },
                                on_change: move |val| is_live_now.set(val == "live"),
                            }
                            if !*is_live_now.read() {
                                ComposerField {
                                    label: "Start Date & Time".to_string(),
                                    required: true,
                                    helper: Some(
                                        "Scheduled rooms are listed under Scheduled and become joinable when you flip the room to live.".to_string(),
                                    ),
                                    input {
                                        id: "scheduled-start",
                                        r#type: "datetime-local",
                                        class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                        value: "{scheduled_start}",
                                        oninput: move |e| scheduled_start.set(e.value()),
                                    }
                                }
                            }
                        }
                    }

                    if can_close {
                        ComposerCard {
                            title: Some("Room Controls".to_string()),
                            description: Some("Ending the room disconnects all active participants.".to_string()),
                            button {
                                r#type: "button",
                                class: "w-full py-2.5 text-destructive border border-destructive/30 hover:bg-destructive/10 rounded-xl transition text-sm font-medium cursor-pointer",
                                disabled: *is_submitting.read(),
                                onclick: move |_| show_close_confirm.set(true),
                                "Close Room"
                            }
                        }
                    }
                }
            }
        }
        if *show_close_confirm.read() {
            ConfirmModal {
                title: "Close Room?".to_string(),
                message: "All attendees will be disconnected. The room will show as CLOSED in the feed.".to_string(),
                confirm_text: Some("Close Room".to_string()),
                cancel_text: Some("Cancel".to_string()),
                on_confirm: handle_close_room,
                on_cancel: move |_| show_close_confirm.set(false),
            }
        }

        if *show_seed_dialog.read() {
            ConfirmModal {
                title: "Set Up Audio Servers?".to_string(),
                message: "You don't have audio servers configured yet. Use the public nostrnests.com defaults? You can change these later in Settings.".to_string(),
                confirm_text: Some("Use Defaults".to_string()),
                cancel_text: Some("Skip".to_string()),
                on_confirm: handle_seed_confirm,
                on_cancel: move |_| show_seed_dialog.set(false),
            }
        }
    }
}

/// Parse an HTML `datetime-local` value ("YYYY-MM-DDTHH:MM") into unix
/// seconds. The input's semantics are local time, so convert via the
/// platform's local clock.
#[cfg(feature = "web")]
fn datetime_local_to_unix(s: &str) -> Option<u64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    // `new Date("YYYY-MM-DDTHH:MM[:SS]")` without a timezone suffix is
    // parsed as LOCAL time per the ES spec — matching the input type.
    // `datetime-local` values are "YYYY-MM-DDTHH:MM", but inputs with
    // second-granularity steps submit "…THH:MM:SS" — only append the
    // seconds slot when it's missing, else "…:SS:00" parses to NaN.
    let padded = if s.matches(':').count() == 1 {
        format!("{s}:00")
    } else {
        s.to_string()
    };
    let js_date = js_sys::Date::new(&wasm_bindgen::JsValue::from_str(&padded));
    let ms = js_date.get_time();
    if ms.is_nan() {
        return None;
    }
    Some((ms / 1000.0) as u64)
}

/// Format a unix-seconds timestamp as an HTML `datetime-local` value
/// ("YYYY-MM-DDTHH:MM") in local time.
#[cfg(feature = "web")]
fn unix_to_datetime_local(ts: u64) -> String {
    let d = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(ts as f64 * 1000.0));
    // get_month() is 0-based.
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}",
        d.get_full_year(),
        d.get_month() + 1,
        d.get_date(),
        d.get_hours(),
        d.get_minutes()
    )
}

#[cfg(not(feature = "web"))]
fn datetime_local_to_unix(s: &str) -> Option<u64> {
    let s = s.trim();
    // Accept both minute- and second-granularity `datetime-local` values.
    let dt = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S")
        .or_else(|_| chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M"))
        .ok()?;
    use chrono::TimeZone;
    chrono::Local
        .from_local_datetime(&dt)
        .single()
        .map(|dt| dt.timestamp().max(0) as u64)
}

#[cfg(not(feature = "web"))]
fn unix_to_datetime_local(ts: u64) -> String {
    use chrono::TimeZone;
    match chrono::Local.timestamp_opt(ts as i64, 0).single() {
        Some(dt) => dt.format("%Y-%m-%dT%H:%M").to_string(),
        None => String::new(),
    }
}
