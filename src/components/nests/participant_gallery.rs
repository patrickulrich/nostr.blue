use crate::components::icons::HandIcon;
use crate::components::UserAvatar;
use crate::stores::profiles;
use crate::utils::format::format_npub_short;
use crate::utils::nips::nip53::RoomPresence;
use dioxus::prelude::*;

#[derive(Props, Clone, PartialEq)]
pub struct ParticipantGalleryProps {
    pub participants: Vec<RoomPresence>,
    #[props(default = None)]
    pub max_display: Option<usize>,
    #[props(default = None)]
    pub on_select: Option<EventHandler<String>>,
}

#[component]
pub fn ParticipantGallery(props: ParticipantGalleryProps) -> Element {
    let max = props.max_display.unwrap_or(40);
    let displayed: Vec<&RoomPresence> = props.participants.iter().take(max).collect();
    let overflow_count = props.participants.len().saturating_sub(max);

    rsx! {
        div { class: "grid grid-cols-4 sm:grid-cols-5 md:grid-cols-6 gap-2.5",
            for participant in displayed {
                ParticipantAvatar {
                    key: "{participant.pubkey}",
                    participant: participant.clone(),
                    on_select: props.on_select,
                }
            }
            if overflow_count > 0 {
                div { class: "flex flex-col items-center justify-center gap-1 p-1.5",
                    div { class: "w-11 h-11 rounded-full bg-muted flex items-center justify-center text-xs font-semibold text-muted-foreground",
                        "+{overflow_count}"
                    }
                    span { class: "text-[11px] text-muted-foreground", "more" }
                }
            }
        }
    }
}

#[component]
fn ParticipantAvatar(
    participant: RoomPresence,
    on_select: Option<EventHandler<String>>,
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
    let pk_click = pubkey.clone();

    rsx! {
        button {
            r#type: "button",
            class: "flex flex-col items-center gap-1 p-1.5 rounded-xl hover:bg-accent/60 transition cursor-pointer text-center min-w-0",
            aria_label: "{display_name}",
            onclick: move |_| {
                if let Some(cb) = on_select {
                    cb.call(pk_click.clone());
                }
            },
            div { class: "relative",
                UserAvatar {
                    picture: avatar_url,
                    name: display_name.clone(),
                    class: "w-11 h-11 rounded-full ring-1 ring-border".to_string(),
                    author_pubkey: Some(pubkey.clone()),
                }
                if participant.hand_raised {
                    span {
                        class: "absolute -top-1 -right-1 w-5 h-5 rounded-full bg-amber-500 text-white border-2 border-background flex items-center justify-center",
                        title: "Hand raised",
                        HandIcon { class: "w-3 h-3".to_string() }
                    }
                }
            }
            span { class: "text-[11px] text-muted-foreground truncate w-full",
                "{display_name}"
            }
        }
    }
}
