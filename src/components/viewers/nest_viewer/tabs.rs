//! Room tabs (Chat / Audience / Hands) and speaker-invitation consent dialog
//! for [`super::NestViewer`].

use crate::components::modal::{DialogDescription, DialogTitle, Modal};
use crate::components::nests::{NestChat, ParticipantGallery, SpeakerQueue};
use crate::stores::nest_room_store::{self, NestRoomStateStoreExt, RoomTab, NEST_ROOM};
use crate::utils::nips::nip53::RoomPresence;
use dioxus::prelude::*;

#[component]
pub(super) fn NestRoomTabs(
    room_coordinate: String,
    room_author: String,
    room_d_tag: String,
    room_relays: Vec<String>,
    participants: Vec<RoomPresence>,
    hand_raised_participants: Vec<RoomPresence>,
    is_host: bool,
    on_select_participant: EventHandler<String>,
    on_approve: EventHandler<String>,
    on_deny: EventHandler<String>,
) -> Element {
    let active_tab = *NEST_ROOM.resolve().active_room_tab().read();
    let audience_count = participants
        .iter()
        .filter(|p| !p.publishing && !p.onstage)
        .count();
    let speaker_request_count = hand_raised_participants.len() as u32;
    let show_hands_tab = is_host && !hand_raised_participants.is_empty();
    let effective_tab = if active_tab == RoomTab::Hands && !show_hands_tab {
        RoomTab::Chat
    } else {
        active_tab
    };

    rsx! {
        div { class: "border-t border-border flex flex-col flex-1 min-h-0",
            div { class: "flex border-b border-border shrink-0 bg-card/40",
                button {
                    r#type: "button",
                    class: if effective_tab == RoomTab::Chat {
                        "flex-1 px-4 py-2.5 text-sm font-semibold border-b-2 border-primary text-primary cursor-pointer"
                    } else {
                        "flex-1 px-4 py-2.5 text-sm font-medium border-b-2 border-transparent text-muted-foreground hover:text-foreground transition cursor-pointer"
                    },
                    onclick: move |_| nest_room_store::set_active_room_tab(RoomTab::Chat),
                    "Chat"
                }
                button {
                    r#type: "button",
                    class: if effective_tab == RoomTab::Audience {
                        "flex-1 px-4 py-2.5 text-sm font-semibold border-b-2 border-primary text-primary cursor-pointer"
                    } else {
                        "flex-1 px-4 py-2.5 text-sm font-medium border-b-2 border-transparent text-muted-foreground hover:text-foreground transition cursor-pointer"
                    },
                    onclick: move |_| nest_room_store::set_active_room_tab(RoomTab::Audience),
                    span { "Audience" }
                    if audience_count > 0 {
                        span { class: "ml-1.5 text-xs text-muted-foreground", "({audience_count})" }
                    }
                }
                if show_hands_tab {
                    button {
                        r#type: "button",
                        class: if effective_tab == RoomTab::Hands {
                            "flex-1 px-4 py-2.5 text-sm font-semibold border-b-2 border-primary text-primary cursor-pointer"
                        } else {
                            "flex-1 px-4 py-2.5 text-sm font-medium border-b-2 border-transparent text-muted-foreground hover:text-foreground transition cursor-pointer"
                        },
                        onclick: move |_| nest_room_store::set_active_room_tab(RoomTab::Hands),
                        span { "Hands" }
                        span { class: "ml-1.5 px-1.5 py-0.5 rounded-full bg-amber-500/20 text-amber-600 dark:text-amber-400 text-[11px] font-bold",
                            "{speaker_request_count}"
                        }
                    }
                }
            }

            div { class: "flex-1 overflow-y-auto scrollbar-minimal min-h-0 flex flex-col",
                match effective_tab {
                    RoomTab::Chat => rsx! {
                        NestChat {
                            room_coordinate,
                            room_author,
                            room_d_tag,
                            room_relays,
                        }
                    },
                    RoomTab::Audience => rsx! {
                        div { class: "p-4",
                            if audience_count > 0 {
                                ParticipantGallery {
                                    participants: participants
                                        .iter()
                                        .filter(|p| !p.publishing && !p.onstage)
                                        .cloned()
                                        .collect(),
                                    max_display: Some(60),
                                    on_select: Some(on_select_participant),
                                }
                            } else {
                                p { class: "text-sm text-muted-foreground text-center py-8",
                                    "No listeners in the audience yet"
                                }
                            }
                        }
                    },
                    RoomTab::Hands => rsx! {
                        div { class: "p-4",
                            SpeakerQueue {
                                hand_raised_participants,
                                is_host,
                                on_approve,
                                on_deny,
                            }
                        }
                    },
                }
            }
        }
    }
}

/// Speaker-invitation consent dialog. Raised when the host promotes the joined
/// listener to speaker; the microphone is not touched until "Join stage muted"
/// is clicked, and any dismissal is a decline.
#[component]
pub(super) fn SpeakerInviteDialog(
    on_accept: EventHandler<()>,
    on_decline: EventHandler<()>,
) -> Element {
    let open = use_signal(|| true);
    rsx! {
        Modal {
            open,
            on_close: Some(EventHandler::new(move |_| on_decline.call(()))),
            class: "w-full max-w-md p-6".to_string(),
            DialogTitle { class: "text-lg font-bold", "Invited to speak" }
            DialogDescription { class: "text-muted-foreground text-sm",
                "The host invited you to join the stage in this Nest. You will start muted — nothing from your microphone is sent until you unmute yourself."
            }
            div { class: "mt-6 flex gap-3 justify-end",
                button {
                    class: "px-4 py-2 rounded-xl hover:bg-accent transition text-sm font-medium cursor-pointer",
                    r#type: "button",
                    onclick: move |_| on_decline.call(()),
                    "Decline"
                }
                button {
                    class: "px-4 py-2 bg-primary text-primary-foreground rounded-xl hover:bg-primary/90 transition text-sm font-semibold cursor-pointer",
                    r#type: "button",
                    onclick: move |_| on_accept.call(()),
                    "Join stage muted"
                }
            }
        }
    }
}
