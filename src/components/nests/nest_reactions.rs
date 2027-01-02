use crate::hooks::use_relay_subscription_to;
use dioxus::prelude::*;

/// How long a floating reaction stays on screen (EGG-06 rule 2: reactions
/// render from observation until `created_at + 30s`, then drop).
const REACTION_DISPLAY_SECS: u64 = 30;

/// Cap on incoming reaction content rendered as a float — relays are
/// untrusted and kind 7 content is freeform.
const MAX_INCOMING_EMOJI_CHARS: usize = 8;

#[derive(Props, Clone, PartialEq)]
pub struct NestReactionsProps {
    pub room_coordinate: String,
    pub is_joined: bool,
    /// Effective relay set for the room (NIP-65 ∪ naddr hints ∪ room
    /// `relays` tag) — same targeting as the other room subscriptions.
    pub relay_urls: Vec<String>,
}

static REACTIONS: &[(&str, &str)] = &[
    ("❤️", "heart"),
    ("👏", "clap"),
    ("🔥", "fire"),
    ("😂", "laugh"),
    ("🎉", "party"),
];

#[component]
pub fn NestReactions(props: NestReactionsProps) -> Element {
    let floating_reactions = use_signal(Vec::<(String, f64, u32)>::new);
    let reaction_counter = use_signal(|| 0u32);
    let mut seen_reaction_ids =
        use_signal(std::collections::HashSet::<nostr::event::EventId>::new);

    // Incoming reactions (kind 7 tagged with the room's `a` coordinate) from
    // other users. Our own sends already render an optimistic local float,
    // so self-echo from relays is skipped; events are deduped by id (multiple
    // relays echo the same reaction). The `since` bound is pinned once per
    // mount so the filter stays PartialEq-stable across re-renders.
    {
        let coordinate = props.room_coordinate.clone();
        let relay_urls = props.relay_urls.clone();
        let mut floats = floating_reactions;
        let mut counter = reaction_counter;
        let my_pk = crate::stores::auth_store::get_pubkey().unwrap_or_default();
        let since_ts = crate::hooks::use_pinned_since(coordinate.clone());
        let has_signer = *crate::stores::nostr_client::HAS_SIGNER.read();
        let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        let reaction_filter = if coordinate.is_empty() || (has_signer && !relays_applied) {
            None
        } else {
            Some(
                nostr::filter::Filter::new()
                    .kind(nostr::event::Kind::Reaction)
                    .custom_tag(
                        nostr::filter::SingleLetterTag::LOWERCASE_A,
                        coordinate.as_str(),
                    )
                    .since(since_ts)
                    .limit(50),
            )
        };
        use_relay_subscription_to(
            reaction_filter,
            None,
            relay_urls,
            move |event: &nostr::event::Event| {
                if event.kind.as_u16() != 7 {
                    return;
                }
                if !my_pk.is_empty() && event.pubkey.to_hex().eq_ignore_ascii_case(&my_pk) {
                    return;
                }
                if !seen_reaction_ids.write().insert(event.id) {
                    return;
                }
                let emoji: String =
                    event.content.trim().chars().take(MAX_INCOMING_EMOJI_CHARS).collect();
                if emoji.is_empty() {
                    return;
                }
                let id = *counter.peek();
                counter.set(id + 1);
                let now = crate::platform::timestamp::now_secs() as f64;
                floats.write().push((emoji, now, id));
            },
        );
    }

    // Float GC — runs regardless of joined state so late-expiring floats
    // from a just-left session still clear, skipping `.write()` whenever the
    // list is empty or no reaction has expired yet.
    {
        let mut reactions = floating_reactions;
        use_future(move || async move {
            loop {
                crate::platform::timer::sleep_ms(1000).await;
                if reactions.peek().is_empty() {
                    continue;
                }
                let now = crate::platform::timestamp::now_secs();
                let has_expired = reactions
                    .peek()
                    .iter()
                    .any(|(_, created, _)| now.saturating_sub(*created as u64) >= REACTION_DISPLAY_SECS);
                if has_expired {
                    reactions.write().retain(|(_, created, _)| {
                        now.saturating_sub(*created as u64) < REACTION_DISPLAY_SECS
                    });
                }
            }
        });
    }

    if !props.is_joined {
        return rsx! {};
    }

    let coord = props.room_coordinate.clone();
    let relays_for_send = props.relay_urls.clone();

    rsx! {
        div { class: "relative",
            div { class: "flex items-center gap-2 py-2 px-4",
                for (emoji, _label) in REACTIONS {
                    {
                        let emoji = emoji.to_string();
                        let coord = coord.clone();
                        let relays = relays_for_send.clone();
                        rsx! {
                            button {
                                class: "w-10 h-10 rounded-full bg-muted hover:bg-accent flex items-center justify-center text-lg transition active:scale-90",
                                onclick: move |_: dioxus::prelude::Event<MouseData>| {
                                    let emoji_for_send = emoji.clone();
                                    let emoji_for_float = emoji.clone();
                                    let coord = coord.clone();
                                    let relays = relays.clone();
                                    let mut counter = reaction_counter;
                                    let mut floats = floating_reactions;
                                    spawn(async move {
                                        let _ = send_reaction(&coord, &emoji_for_send, &relays).await;
                                    });
                                    let id = *counter.peek();
                                    counter.set(id + 1);
                                    let now = crate::platform::timestamp::now_secs() as f64;
                                    let mut floats_mut = floats.write();
                                    floats_mut.push((emoji_for_float, now, id));
                                },
                                "{emoji}"
                            }
                        }
                    }
                }
            }
            div { class: "absolute bottom-full left-0 right-0 pointer-events-none overflow-hidden h-20",
                for (emoji, _created, id) in floating_reactions.read().iter() {
                    div {
                        key: "{id}",
                        class: "absolute animate-float-up text-2xl",
                        style: "left: {(*id as f64 * 15.0) % 80.0}%; bottom: 0px;",
                        "{emoji}"
                    }
                }
            }
        }
    }
}

async fn send_reaction(
    room_coordinate: &str,
    emoji: &str,
    relay_urls: &[String],
) -> Result<(), String> {
    if !*crate::stores::nostr_client::HAS_SIGNER.peek() {
        return Err("Sign in required to react".to_string());
    }
    let _pubkey = crate::stores::auth_store::get_pubkey().ok_or("Not authenticated")?;
    let tags = vec![nostr::event::Tag::custom("a", [room_coordinate])];
    let builder =
        nostr::event::EventBuilder::new(nostr::event::Kind::Reaction, emoji).tags(tags);
    crate::stores::publish_queue::enqueue_builder_to_relays_and_outbox(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other("nest-reaction".to_string()),
        relay_urls,
    )
    .await?;
    Ok(())
}
