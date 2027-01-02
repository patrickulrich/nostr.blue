use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{FlagIcon, ZapIcon};
use crate::components::note_card::NoteFollowReportBanner;
use crate::components::wot::WotAuthorCue;
use crate::components::{EmojiPicker, ReportModal, RichContent, UserAvatar, ZapModal};
use crate::hooks::{use_mute_block_cache, use_relay_subscription, use_relay_subscription_to, use_stale_guard};
use crate::routes::Route;
use crate::stores::nostr_client::{
    fetch_events_aggregated, fetch_with_client, get_client, FetchProfile, FetchTarget, HAS_SIGNER,
};
use crate::stores::profiles;
use crate::utils::custom_emoji::{build_custom_emoji_tags, EmojiSelection};
use crate::utils::format::format_npub_short;
use crate::utils::profile_prefetch;
use dioxus::prelude::*;
use nostr_sdk::prelude::*;

#[derive(Props, Clone, PartialEq)]
pub struct NestChatProps {
    pub room_coordinate: String,
    pub room_author: String,
    pub room_d_tag: String,
    /// Room-scoped relays (NIP-65 ∪ naddr hints ∪ room `relays` tag).
    #[props(default)]
    pub room_relays: Vec<String>,
}

#[component]
pub fn NestChat(props: NestChatProps) -> Element {
    let mut messages = use_signal(Vec::<nostr::event::Event>::new);
    let mut loading = use_signal(|| false);
    let mut message_input = use_signal(String::new);
    let mut sending = use_signal(|| false);
    let has_signer = use_memo(move || *HAS_SIGNER.read());
    let (muted_posts, blocked_users, _muted_words) = use_mute_block_cache();
    let chat_container_id = format!("nest-chat-{}-{}", props.room_author, props.room_d_tag);
    let a_tag = format!("30312:{}:{}", props.room_author, props.room_d_tag);
    let a_tag_for_send_keydown = a_tag.clone();
    let a_tag_for_send_click = a_tag.clone();
    let chat_id_for_onscroll = chat_container_id.clone();

    let backfill_guard = use_stale_guard();
    let scroll_guard = use_stale_guard();
    let mut loaded_room_tag: Signal<Option<String>> = use_signal(|| None);
    let mut is_first_scroll = use_signal(|| true);
    let mut user_scrolled_up = use_signal(|| false);
    let mut last_scroll_cid = use_signal(|| chat_container_id.clone());
    let room_relays_for_send = props.room_relays.clone();

    use_effect(use_reactive(
        (&props.room_author, &props.room_d_tag, &props.room_relays),
        move |(author, dtag, room_relays)| {
            let tag = format!("30312:{}:{}", author, dtag);
            let switching_from_other_room = loaded_room_tag
                .peek()
                .as_deref()
                .is_some_and(|prev| prev != tag.as_str());
            if switching_from_other_room {
                loaded_room_tag.set(Some(tag.clone()));
                messages.set(Vec::new());
                is_first_scroll.set(true);
                user_scrolled_up.set(false);
            }

            let has_signer_now = *HAS_SIGNER.read();
            let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
            if has_signer_now && !relays_applied {
                return;
            }
            if loaded_room_tag.peek().as_deref() != Some(tag.as_str()) {
                loaded_room_tag.set(Some(tag.clone()));
            }
            let stamp = backfill_guard.bump();
            if messages.peek().is_empty() {
                loading.set(true);
            }
            spawn(async move {
                if PublicKey::parse(&author).is_ok() {
                    let filter = Filter::new()
                        .kind(Kind::from(1311))
                        .custom_tag(SingleLetterTag::from_char('a').unwrap(), tag.as_str())
                        .limit(200);
                    let global = || async {
                        fetch_events_aggregated(filter.clone(), std::time::Duration::from_secs(10))
                            .await
                    };
                    let fetched = if !room_relays.is_empty() {
                        match get_client() {
                            Some(client) => {
                                let targets: Vec<(RelayUrl, Vec<Filter>)> = room_relays
                                    .iter()
                                    .filter_map(|r| RelayUrl::parse(r).ok())
                                    .map(|url| (url, vec![filter.clone()]))
                                    .collect();
                                if targets.is_empty() {
                                    global().await
                                } else {
                                    fetch_with_client(
                                        &client,
                                        FetchTarget::Targeted(targets),
                                        FetchProfile::Std,
                                    )
                                    .await
                                    .map_err(|e| e.to_string())
                                }
                            }
                            None => global().await,
                        }
                    } else {
                        global().await
                    };
                    if backfill_guard.is_stale(stamp) {
                        return;
                    }
                    match fetched {
                        Ok(events) => {
                            let mut merged = messages.peek().clone();
                            for ev in events {
                                if !merged.iter().any(|existing| existing.id == ev.id) {
                                    merged.push(ev);
                                }
                            }
                            merged.sort_compact_by_key(|a| a.created_at);
                            if merged.len() > 200 {
                                let excess = merged.len() - 200;
                                merged.drain(0..excess);
                            }
                            messages.set(merged);
                        }
                        Err(e) => {
                            log::error!("Failed to fetch nest chat messages: {}", e);
                        }
                    }
                }
                if !backfill_guard.is_stale(stamp) {
                    loading.set(false);
                }
            });
        },
    ));

    {
        let a_tag = format!("30312:{}:{}", props.room_author, props.room_d_tag);
        let chat_since = crate::hooks::use_pinned_since(a_tag.clone());
        let chat_filter = if PublicKey::parse(&props.room_author).is_ok() {
            Some(
                Filter::new()
                    .kind(Kind::from(1311))
                    .custom_tag(SingleLetterTag::from_char('a').unwrap(), a_tag.as_str())
                    .since(chat_since),
            )
        } else {
            None
        };
        let relays_for_chat = props.room_relays.clone();
        let targeted_filter = if !relays_for_chat.is_empty() {
            chat_filter.clone()
        } else {
            None
        };
        let pool_filter = if relays_for_chat.is_empty() {
            chat_filter
        } else {
            None
        };
        use_relay_subscription_to(
            targeted_filter,
            None,
            relays_for_chat,
            move |event: &nostr::event::Event| {
                handle_chat_event(event, &mut messages);
            },
        );
        use_relay_subscription(pool_filter, move |event: &nostr::event::Event| {
            handle_chat_event(event, &mut messages);
        });
    }

    let msg_count_for_scroll = messages.read().len();
    use_effect(use_reactive(
        (&chat_container_id, &msg_count_for_scroll),
        move |(container_id, msg_count)| {
            if *last_scroll_cid.peek() != container_id {
                last_scroll_cid.set(container_id.clone());
                is_first_scroll.set(true);
                user_scrolled_up.set(false);
            }
            if msg_count == 0 {
                return;
            }
            let was_first = *is_first_scroll.peek();
            if !was_first && *user_scrolled_up.peek() {
                return;
            }
            let stamp = scroll_guard.bump();
            spawn(async move {
                crate::platform::timer::sleep_ms(50).await;
                if scroll_guard.is_stale(stamp) {
                    return;
                }
                if !was_first {
                    if *user_scrolled_up.peek() {
                        return;
                    }
                    let dist = measure_nest_chat_distance_from_bottom(&container_id).await;
                    if scroll_guard.is_stale(stamp) {
                        return;
                    }
                    if dist > 120.0 {
                        user_scrolled_up.set(true);
                        return;
                    }
                }
                scroll_nest_chat_to_bottom(&container_id).await;
                if !scroll_guard.is_stale(stamp) {
                    is_first_scroll.set(false);
                    user_scrolled_up.set(false);
                }
            });
        },
    ));

    use_effect(move || {
        let msg_count = messages.read().len();
        spawn(async move {
            if msg_count == 0 {
                return;
            }
            let current_messages = messages.peek().clone();
            profile_prefetch::prefetch_event_authors(&current_messages).await;
        });
    });

    let perform_send = move |content: String, tag_clone: String| {
        let room_relays = room_relays_for_send.clone();
        spawn(async move {
            if get_client().is_some() {
                let tag = Tag::custom("a", vec![tag_clone.clone()]);
                let builder = EventBuilder::new(Kind::from(1311), content.clone())
                    .tag(tag)
                    .tags(build_custom_emoji_tags(&content));
                match crate::stores::publish_queue::enqueue_builder_to_relays_and_outbox(
                    builder,
                    crate::stores::publish_queue::types::QueueEventType::Other("nest".to_string()),
                    &room_relays,
                )
                .await
                {
                    Ok(event) => {
                        message_input.set(String::new());
                        user_scrolled_up.set(false);
                        let already_exists = messages.read().iter().any(|e| e.id == event.id);
                        if !already_exists {
                            let mut msgs = messages.write();
                            msgs.push(event);
                            let len = msgs.len();
                            if len > 200 {
                                msgs.drain(0..(len - 200));
                            }
                        }
                    }
                    Err(e) => {
                        log::error!("Failed to send nest chat message: {}", e);
                    }
                }
            }
            sending.set(false);
        });
    };

    let visible_messages: Vec<nostr::event::Event> = {
        let blocked_snap = blocked_users.read();
        let muted_snap = muted_posts.read();
        messages
            .read()
            .iter()
            .filter(|e| {
                let pk = e.pubkey.to_hex();
                let id = e.id.to_hex();
                let is_blocked = blocked_snap.as_ref().is_some_and(|s| s.contains(&pk));
                let is_muted = muted_snap.as_ref().is_some_and(|s| s.contains(&id));
                !is_blocked && !is_muted
            })
            .cloned()
            .collect()
    };

    let perform_send_keydown = perform_send.clone();
    rsx! {
        div { class: "flex-1 min-h-0 flex flex-col bg-background",
            div { class: "shrink-0 px-4 py-2.5 border-b border-border flex items-center justify-between",
                h3 { class: "font-semibold text-sm text-foreground", "Room Chat" }
                span { class: "text-xs text-muted-foreground", "{visible_messages.len()}" }
            }
            div {
                id: "{chat_container_id}",
                class: "flex-1 overflow-y-auto p-4 space-y-3 scrollbar-minimal",
                onscroll: move |_| {
                    let cid = chat_id_for_onscroll.clone();
                    spawn(async move {
                        let dist = measure_nest_chat_distance_from_bottom(&cid).await;
                        let away = dist > 120.0;
                        if *user_scrolled_up.peek() != away {
                            user_scrolled_up.set(away);
                        }
                    });
                },
                if *loading.read() {
                    div { class: "flex items-center justify-center h-full text-sm text-muted-foreground",
                        "Loading messages…"
                    }
                } else if visible_messages.is_empty() {
                    div { class: "flex items-center justify-center h-full text-muted-foreground text-center text-sm",
                        div {
                            "No messages yet."
                            br {}
                            "Start the conversation!"
                        }
                    }
                } else {
                    for message in &visible_messages {
                        NestChatMessage {
                            key: "{message.id}",
                            event: message.clone(),
                            room_coordinate: props.room_coordinate.clone(),
                            room_relays: props.room_relays.clone(),
                            on_mention: move |handle: String| {
                                let cur = message_input.peek().clone();
                                let next = if cur.is_empty() {
                                    format!("{handle} ")
                                } else {
                                    format!("{cur} {handle} ")
                                };
                                message_input.set(next);
                            },
                        }
                    }
                }
            }
            if *has_signer.read() {
                div { class: "shrink-0 p-3 border-t border-border bg-card/50",
                    div { class: "flex items-center gap-2",
                        EmojiPicker {
                            icon_only: true,
                            on_emoji_selected: move |selection: EmojiSelection| {
                                let current = message_input.read().clone();
                                message_input.set(format!(
                                    "{}{}",
                                    current,
                                    selection.insertion_text()
                                ));
                            },
                        }
                        input {
                            r#type: "text",
                            class: "flex-1 px-3 py-2 text-sm bg-background border border-border rounded-xl focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                            placeholder: "Send a message…",
                            value: "{message_input.read()}",
                            disabled: *sending.read(),
                            oninput: move |e| message_input.set(e.value().clone()),
                            onkeydown: move |e| {
                                if e.key() == Key::Enter && !e.modifiers().shift() {
                                    e.prevent_default();
                                    let content = message_input.read().clone();
                                    if content.trim().is_empty()
                                        || *sending.read()
                                        || !*has_signer.read()
                                    {
                                        return;
                                    }
                                    sending.set(true);
                                    perform_send_keydown(content, a_tag_for_send_keydown.clone());
                                }
                            },
                        }
                        button {
                            r#type: "button",
                            class: "px-3.5 py-2 bg-blue-500 hover:bg-blue-600 text-white text-sm font-semibold rounded-xl transition disabled:opacity-50 disabled:cursor-not-allowed cursor-pointer",
                            disabled: *sending.read() || message_input.read().trim().is_empty(),
                            onclick: move |_| {
                                let content = message_input.read().clone();
                                if content.trim().is_empty()
                                    || *sending.read()
                                    || !*has_signer.read()
                                {
                                    return;
                                }
                                sending.set(true);
                                perform_send(content, a_tag_for_send_click.clone());
                            },
                            if *sending.read() { "…" } else { "Send" }
                        }
                    }
                }
            } else {
                div { class: "p-3 border-t border-border text-center text-xs text-muted-foreground",
                    "Sign in to participate in room chat"
                }
            }
        }
    }
}

#[component]
fn NestChatMessage(
    event: nostr::event::Event,
    room_coordinate: String,
    room_relays: Vec<String>,
    on_mention: EventHandler<String>,
) -> Element {
    let mut show_zap = use_signal(|| false);
    let mut show_report = use_signal(|| false);

    let author_pubkey = event.pubkey.to_hex();
    let meta = profiles::get_profile_tracked(&author_pubkey);
    if meta.is_none() {
        profiles::queue_profile_request(author_pubkey.clone());
    }
    let author_name = meta
        .as_ref()
        .and_then(|m| m.display_name.clone().or_else(|| m.name.clone()))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format_npub_short(&author_pubkey));
    let author_picture = meta.as_ref().and_then(|m| m.picture.clone());
    let lud16 = meta.as_ref().and_then(|m| m.lud16.clone());
    let lud06 = meta.as_ref().and_then(|m| m.lud06.clone());
    let timestamp = event.created_at;
    let npub_mention = nostr::key::PublicKey::from_hex(&author_pubkey)
        .ok()
        .and_then(|pk| pk.to_bech32().ok())
        .map(|npub| format!("nostr:{npub}"))
        .unwrap_or_else(|| format!("@{author_name}"));

    rsx! {
        div { class: "group flex gap-2.5",
            Link {
                to: Route::AddressViewer {
                    address: crate::utils::nips::nip19_urls::profile_route_id(&author_pubkey),
                },
                class: "shrink-0 mt-0.5",
                UserAvatar {
                    picture: author_picture,
                    name: author_name.clone(),
                    class: "w-7 h-7 rounded-full".to_string(),
                    author_pubkey: Some(author_pubkey.clone()),
                }
            }
            div { class: "flex-1 min-w-0",
                div { class: "flex items-center gap-1.5 flex-wrap",
                    Link {
                        to: Route::AddressViewer {
                            address: crate::utils::nips::nip19_urls::profile_route_id(&author_pubkey),
                        },
                        class: "font-semibold text-xs text-foreground hover:underline truncate",
                        "{author_name}"
                    }
                    WotAuthorCue { author_pubkey: author_pubkey.clone() }
                    span { class: "text-[11px] text-muted-foreground",
                        "{crate::utils::time::to_human_datetime(timestamp)}"
                    }
                    div { class: "ml-auto flex items-center gap-1 opacity-100 sm:opacity-0 sm:group-hover:opacity-100 transition-opacity",
                        button {
                            r#type: "button",
                            aria_label: "Mention {author_name}",
                            title: "Reply / mention",
                            class: "px-1.5 py-0.5 rounded text-[11px] text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                            onclick: move |_| on_mention.call(npub_mention.clone()),
                            "@"
                        }
                        button {
                            r#type: "button",
                            aria_label: "Zap message",
                            title: "Zap",
                            class: "p-1 rounded text-muted-foreground hover:text-amber-500 hover:bg-accent transition cursor-pointer",
                            onclick: move |_| show_zap.set(true),
                            ZapIcon { class: "w-3 h-3".to_string() }
                        }
                        button {
                            r#type: "button",
                            aria_label: "Report message",
                            title: "Report",
                            class: "p-1 rounded text-muted-foreground hover:text-destructive hover:bg-accent transition cursor-pointer",
                            onclick: move |_| show_report.set(true),
                            FlagIcon { class: "w-3 h-3".to_string() }
                        }
                    }
                }
                div { class: "text-sm mt-0.5 break-words",
                    RichContent {
                        content: event.content.clone(),
                        tags: event.tags.to_vec(),
                    }
                }
                NoteFollowReportBanner { event_id: event.id.to_hex() }
            }
        }
        if *show_zap.read() {
            ZapModal {
                recipient_pubkey: author_pubkey.clone(),
                recipient_name: author_name.clone(),
                lud16,
                lud06,
                event_id: Some(event.id.to_hex()),
                relay_hints: Some(room_relays.clone()),
                extra_tags: vec![Tag::custom("a", [room_coordinate.as_str()])],
                on_close: move |_| show_zap.set(false),
            }
        }
        if *show_report.read() {
            ReportModal {
                event_id: event.id.to_hex(),
                author_pubkey: author_pubkey.clone(),
                on_close: move |_| show_report.set(false),
            }
        }
    }
}

fn handle_chat_event(event: &nostr::event::Event, messages: &mut Signal<Vec<nostr::event::Event>>) {
    let already_exists = messages.read().iter().any(|e| e.id == event.id);
    if !already_exists {
        let mut msgs = messages.write();
        let insert_at = msgs
            .iter()
            .position(|msg| msg.created_at > event.created_at)
            .unwrap_or(msgs.len());
        msgs.insert(insert_at, event.clone());
        let len = msgs.len();
        if len > 200 {
            msgs.drain(0..(len - 200));
        }
    }
}

async fn measure_nest_chat_distance_from_bottom(element_id: &str) -> f64 {
    #[cfg(feature = "web")]
    {
        if let Some(window) = web_sys::window()
            && let Some(doc) = window.document()
            && let Some(el) = doc.get_element_by_id(element_id)
        {
            let dist = el.scroll_height() - el.scroll_top() - el.client_height();
            return f64::from(dist.max(0));
        }
        0.0
    }
    #[cfg(not(feature = "web"))]
    {
        let escaped = serde_json::to_string(element_id).unwrap_or_else(|_| "\"\"".to_string());
        let script = format!(
            "return (() => {{ const el = document.getElementById({escaped}); if (!el) return 0; return Math.max(0, el.scrollHeight - el.scrollTop - el.clientHeight); }})()"
        );
        document::eval(&script)
            .await
            .ok()
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0)
    }
}

async fn scroll_nest_chat_to_bottom(element_id: &str) {
    #[cfg(feature = "web")]
    {
        if let Some(window) = web_sys::window()
            && let Some(doc) = window.document()
            && let Some(el) = doc.get_element_by_id(element_id)
        {
            el.set_scroll_top(el.scroll_height());
        }
    }
    #[cfg(not(feature = "web"))]
    {
        let escaped = serde_json::to_string(element_id).unwrap_or_else(|_| "\"\"".to_string());
        let _ = document::eval(&format!(
            "(() => {{ const el = document.getElementById({escaped}); if (el) el.scrollTop = el.scrollHeight; }})()"
        ))
        .await;
    }
}
