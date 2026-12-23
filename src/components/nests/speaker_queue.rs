use crate::components::icons::{CheckIcon, HandIcon, XIcon};
use crate::components::UserAvatar;
use crate::stores::profiles;
use crate::utils::format::format_npub_short;
use crate::utils::nips::nip53::RoomPresence;
use dioxus::prelude::*;

#[derive(Props, Clone, PartialEq)]
pub struct SpeakerQueueProps {
    pub hand_raised_participants: Vec<RoomPresence>,
    pub is_host: bool,
    pub on_approve: EventHandler<String>,
    pub on_deny: EventHandler<String>,
}

#[component]
pub fn SpeakerQueue(props: SpeakerQueueProps) -> Element {
    let hand_raised: Vec<&RoomPresence> = props
        .hand_raised_participants
        .iter()
        .filter(|p| p.hand_raised && !p.onstage && !p.publishing)
        .collect();

    if hand_raised.is_empty() {
        return rsx! {};
    }

    let count = hand_raised.len();

    rsx! {
        div { class: "border border-border rounded-2xl overflow-hidden bg-card",
            div { class: "px-4 py-3 bg-muted/40 flex items-center justify-between border-b border-border/60",
                div { class: "flex items-center gap-2",
                    HandIcon { class: "w-4 h-4 text-amber-500".to_string() }
                    span { class: "text-sm font-semibold text-foreground",
                        if props.is_host {
                            "Speaker Requests ({count})"
                        } else if count == 1 {
                            "1 speaker requested"
                        } else {
                            "{count} speakers requested"
                        }
                    }
                }
            }
            if props.is_host {
                div { class: "divide-y divide-border/60",
                    for participant in &hand_raised {
                        SpeakerRequestItem {
                            key: "{participant.pubkey}",
                            participant: (*participant).clone(),
                            on_approve: props.on_approve,
                            on_deny: props.on_deny,
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn SpeakerRequestItem(
    participant: RoomPresence,
    on_approve: EventHandler<String>,
    on_deny: EventHandler<String>,
) -> Element {
    let pubkey = participant.pubkey.clone();
    let meta = profiles::get_profile_tracked(&pubkey);
    if meta.is_none() {
        profiles::queue_profile_request(pubkey.clone());
    }
    let display_name = meta
        .as_ref()
        .and_then(|m| m.display_name.clone().or_else(|| m.name.clone()))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format_npub_short(&pubkey));
    let avatar_url = meta.and_then(|m| m.picture);
    let npub_short = format_npub_short(&pubkey);

    let pk_for_approve = pubkey.clone();
    let pk_for_deny = pubkey.clone();

    rsx! {
        div { class: "flex items-center justify-between gap-3 px-4 py-3",
            div { class: "flex items-center gap-2.5 min-w-0 flex-1",
                UserAvatar {
                    picture: avatar_url,
                    name: display_name.clone(),
                    class: "w-9 h-9 rounded-full shrink-0".to_string(),
                    author_pubkey: Some(pubkey.clone()),
                }
                div { class: "min-w-0",
                    p { class: "text-sm font-medium text-foreground truncate", "{display_name}" }
                    p { class: "text-[11px] text-muted-foreground font-mono truncate", "{npub_short}" }
                }
            }
            div { class: "flex items-center gap-1.5 shrink-0",
                button {
                    r#type: "button",
                    aria_label: "Invite {display_name} to speak",
                    title: "Invite to speak",
                    class: "px-3 py-1.5 rounded-full bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 hover:bg-emerald-500/25 text-xs font-semibold inline-flex items-center gap-1 transition cursor-pointer",
                    onclick: move |_| on_approve.call(pk_for_approve.clone()),
                    CheckIcon { class: "w-3.5 h-3.5".to_string() }
                    "Invite"
                }
                button {
                    r#type: "button",
                    aria_label: "Dismiss {display_name}",
                    title: "Dismiss",
                    class: "p-1.5 rounded-full bg-muted text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer",
                    onclick: move |_| on_deny.call(pk_for_deny.clone()),
                    XIcon { class: "w-4 h-4".to_string() }
                }
            }
        }
    }
}
