use crate::components::{EmojiPicker, RichContent};
use crate::hooks::{use_relay_subscription, use_relay_subscription_to};
use crate::routes::Route;
use crate::stores::nostr_client::{
    fetch_events_aggregated, fetch_with_client, get_client, FetchProfile, FetchTarget, HAS_SIGNER,
};
use crate::stores::profiles;
use crate::utils::custom_emoji::{build_custom_emoji_tags, EmojiSelection};
use crate::utils::profile_prefetch;
use crate::utils::truncate_pubkey;
use dioxus::prelude::*;
use nostr_sdk::prelude::*;

#[derive(Props, Clone, PartialEq)]
pub struct NestChatProps {
    pub room_coordinate: String,
    pub room_author: String,
    pub room_d_tag: String,
    /// Room-scoped relays (NIP-65 ∪ naddr hints ∪ room `relays` tag). When
    /// non-empty, the live chat subscription targets these relays so
    /// messages on room-specific relays are received without manual relay
    /// addition. Empty falls back to the global pool.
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
    let chat_container_id = format!(
        "nest-chat-{}-{}",
        props.room_author, props.room_d_tag
    );
    let a_tag = format!(
        "30312:{}:{}",
        props.room_author, props.room_d_tag
    );
    let a_tag_for_send_keydown = a_tag.clone();
    let a_tag_for_send_click = a_tag.clone();
    let chat_id_for_scroll = chat_container_id.clone();

    use_effect(use_reactive(
        (&props.room_author, &props.room_d_tag, &props.room_relays),
        move |(author, dtag, room_relays)| {
            let tag = format!("30312:{}:{}", author, dtag);
            messages.set(Vec::new());
            loading.set(true);
            spawn(async move {
                if PublicKey::parse(&author).is_ok() {
                    let filter = Filter::new()
                        .kind(Kind::from(1311))
                        .custom_tag(
                            SingleLetterTag::from_char('a').unwrap(),
                            tag.as_str(),
                        )
                        .limit(200);
                    // Target the backfill at the room's relay set so history
                    // on room-specific relays outside the global pool is
                    // found (the live subscription already targets these).
                    // Falls back to the global pool when the set is empty or
                    // no relay URL parses.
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
                    match fetched {
                        Ok(events) => {
                            let mut sorted = events;
                            sorted.sort_by_key(|a| a.created_at);
                            messages.set(sorted);
                        }
                        Err(e) => {
                            log::error!("Failed to fetch nest chat messages: {}", e);
                        }
                    }
                }
                loading.set(false);
            });
        },
    ));

    {
        let a_tag = format!(
            "30312:{}:{}",
            props.room_author, props.room_d_tag
        );
        let chat_since = crate::hooks::use_pinned_since(a_tag.clone());
        let chat_filter = if PublicKey::parse(&props.room_author).is_ok() {
            Some(
                Filter::new()
                    .kind(Kind::from(1311))
                    .custom_tag(
                        SingleLetterTag::from_char('a').unwrap(),
                        a_tag.as_str(),
                    )
                    .since(chat_since)
                    .limit(0),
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

    #[allow(unused_variables)]
    use_effect(move || {
        let msg_count = messages.read().len();
        let container_id = chat_id_for_scroll.clone();
        spawn(async move {
            if msg_count > 0 {
                crate::platform::timer::sleep_ms(50).await;
                #[cfg(feature = "web")]
                {
                    if let Some(window) = web_sys::window()
                        && let Some(doc) = window.document()
                            && let Some(el) = doc.get_element_by_id(&container_id) {
                                el.set_scroll_top(el.scroll_height());
                            }
                }
                #[cfg(not(feature = "web"))]
                {
                    let element_id =
                        serde_json::to_string(&container_id).unwrap_or_else(|_| "\"\"".to_string());
                    let _ = document::eval(&format!(
                        "(() => {{ const el = document.getElementById({}); if (el) el.scrollTop = el.scrollHeight; }})()",
                        element_id,
                    ))
                    .await;
                }
            }
            let _ = msg_count;
        });
    });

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
        spawn(async move {
            match get_client() {
                Some(_client) => {
                    let tag = Tag::custom("a", vec![tag_clone.clone()]);
                    let builder = EventBuilder::new(Kind::from(1311), content.clone())
                        .tag(tag)
                        .tags(build_custom_emoji_tags(&content));
                    match crate::stores::publish_queue::signing::sign_event_builder(builder).await
                    {
                        Ok(event) => {
                            crate::stores::publish_queue::enqueue(
                                event.clone(),
                                crate::stores::publish_queue::types::QueueEventType::Other(
                                    "nest".to_string(),
                                ),
                                None,
                                std::collections::HashMap::new(),
                            )
                            .await;
                            message_input.set(String::new());
                            let already_exists =
                                messages.read().iter().any(|e| e.id == event.id);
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
                            log::error!("Failed to sign nest chat message: {}", e);
                        }
                    }
                }
                None => {
                    log::error!("Client not initialized");
                }
            }
            sending.set(false);
        });
    };

    rsx! {
        div { class: "flex-1 min-h-0 flex flex-col bg-background",
            div { class: "shrink-0 px-4 py-3 border-b border-border",
                h3 { class: "font-bold text-lg", "Room Chat" }
            }
            div {
                id: "{chat_container_id}",
                class: "flex-1 overflow-y-auto p-4 space-y-3 scrollbar-hide",
                if *loading.read() {
                    div { class: "flex items-center justify-center h-full text-muted-foreground",
                        "Loading messages..."
                    }
                } else if messages.read().is_empty() {
                    div { class: "flex items-center justify-center h-full text-muted-foreground text-center",
                        div {
                            "No messages yet."
                            br {}
                            "Be the first to chat!"
                        }
                    }
                } else {
                    for message in messages.read().clone().iter() {
                        NestChatMessage {
                            key: "{message.id}",
                            event: message.clone(),
                        }
                    }
                }
            }
            if *has_signer.read() {
                div { class: "shrink-0 p-4 border-t border-border",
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
                            class: "flex-1 px-3 py-2 bg-input border border-border rounded-lg focus:outline-hidden focus:ring-2 focus:ring-blue-500",
                            placeholder: "Send a message...",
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
                                    perform_send(
                                        content,
                                        a_tag_for_send_keydown.clone(),
                                    );
                                }
                            },
                        }
                        button {
                            class: "px-4 py-2 bg-blue-500 hover:bg-blue-600 text-white font-medium rounded-lg transition disabled:opacity-50 disabled:cursor-not-allowed",
                            disabled: *sending.read()
                                || message_input.read().trim().is_empty(),
                            onclick: move |_| {
                                let content = message_input.read().clone();
                                if content.trim().is_empty()
                                    || *sending.read()
                                    || !*has_signer.read()
                                {
                                    return;
                                }
                                sending.set(true);
                                perform_send(
                                    content,
                                    a_tag_for_send_click.clone(),
                                );
                            },
                            if *sending.read() {
                                "Sending..."
                            } else {
                                "Send"
                            }
                        }
                    }
                }
            } else {
                div { class: "p-4 border-t border-border text-center text-sm text-muted-foreground",
                    "Sign in to chat"
                }
            }
        }
    }
}

#[component]
fn NestChatMessage(event: nostr::event::Event) -> Element {
    let author_pubkey = event.pubkey.to_string();
    let author_pk_for_metadata = author_pubkey.clone();
    let author_pk_for_name = author_pubkey.clone();
    let metadata = use_memo(move || profiles::get_profile(&author_pk_for_metadata));
    let author_name = use_memo(move || {
        if let Some(ref meta) = *metadata.read() {
            meta.display_name
                .clone()
                .or_else(|| meta.name.clone())
                .unwrap_or_else(|| truncate_pubkey(&author_pk_for_name))
        } else {
            truncate_pubkey(&author_pk_for_name)
        }
    });
    let author_picture = use_memo(move || {
        metadata.read().as_ref().and_then(|m| m.picture.clone())
    });
    let author_pk_for_display = author_pubkey.clone();
    let timestamp = event.created_at;

    rsx! {
        div { class: "flex gap-3",
            Link {
                to: Route::AddressViewer {
                    address: crate::utils::nips::nip19_urls::profile_route_id(
                        &author_pk_for_display,
                    ),
                },
                class: "shrink-0",
                if let Some(pic_url) = author_picture.read().as_ref() {
                    img {
                        src: "{pic_url}",
                        class: "w-8 h-8 rounded-full object-cover",
                        alt: "Avatar",
                        loading: "lazy",
                    }
                } else {
                    div { class: "w-8 h-8 rounded-full bg-blue-600 flex items-center justify-center text-white text-xs font-bold",
                        {
                            let name = author_name.read();
                            let first_char = name
                                .chars()
                                .next()
                                .unwrap_or('?')
                                .to_uppercase()
                                .to_string();
                            rsx! { "{first_char}" }
                        }
                    }
                }
            }
            div { class: "flex-1 min-w-0",
                div { class: "flex items-baseline gap-2",
                    Link {
                        to: Route::AddressViewer {
                            address: crate::utils::nips::nip19_urls::profile_route_id(
                                &author_pk_for_display,
                            ),
                        },
                        class: "font-semibold text-sm hover:underline truncate",
                        "{author_name.read()}"
                    }
                    span { class: "text-xs text-muted-foreground",
                        "{crate::utils::time::to_human_datetime(timestamp)}"
                    }
                }
                div { class: "text-sm mt-1",
                    RichContent {
                        content: event.content.clone(),
                        tags: event.tags.to_vec(),
                    }
                }
            }
        }
    }
}

/// Insert a live chat message into the sorted signal, deduping by event id
/// and trimming to the most recent 200 messages. Extracted so the global and
/// room-scoped subscription branches share the same insertion logic.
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
