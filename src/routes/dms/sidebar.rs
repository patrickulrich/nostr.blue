use super::{conversation_display_name, primary_peer_for};
use crate::components::icons::{
    CheckIcon, EyeOffIcon, FlagIcon, InfoIcon, MoreHorizontalIcon, PinIcon, UsersIcon, VolumeIcon,
    VolumeXIcon,
};
use crate::components::{PopoverBackdrop, UserAvatar};
use crate::routes::Route;
use crate::stores::{dms, profiles};
use crate::utils::time;
use dioxus::prelude::*;

#[component]
pub(super) fn ConversationListItem(
    conversation: dms::Conversation,
    selected: bool,
    preview: String,
    on_select: EventHandler<String>,
    on_report: EventHandler<()>,
) -> Element {
    let mut show_menu = use_signal(|| false);
    let is_group = conversation.is_group();
    let primary_peer = primary_peer_for(&conversation);
    let cached_profile = if is_group {
        None
    } else {
        profiles::get_cached_profile_tracked(&primary_peer)
    };
    let display_name = conversation_display_name(&conversation);
    let picture = cached_profile.as_ref().and_then(|p| p.picture.clone());
    let draft_text = dms::get_dm_draft_tracked(&conversation.pubkey);
    let is_pinned = dms::is_room_pinned(&conversation.pubkey);
    let is_muted = dms::is_room_muted(&conversation.pubkey);
    let is_archived = dms::is_room_archived(&conversation.pubkey);
    let time_ago = conversation
        .messages
        .last()
        .map(|m| time::format_relative_time(m.created_at()))
        .unwrap_or_default();

    let bg_class = if selected {
        "bg-accent/90"
    } else {
        "hover:bg-accent/45"
    };

    let conv_key = conversation.pubkey.clone();
    let conv_key_pin = conv_key.clone();
    let conv_key_read = conv_key.clone();
    let conv_key_mute = conv_key.clone();
    let conv_key_archive = conv_key.clone();

    rsx! {
        div {
            class: "relative px-3.5 py-3 cursor-pointer transition group {bg_class}",
            onclick: move |_| on_select.call(conv_key.clone()),
            div { class: "flex items-center gap-3 min-w-0",
                if is_group {
                    div { class: "w-11 h-11 rounded-full nb-orb-surface text-blue-500 flex items-center justify-center shrink-0",
                        UsersIcon { class: "w-5 h-5".to_string() }
                    }
                } else {
                    UserAvatar {
                        picture,
                        name: display_name.clone(),
                        class: "w-11 h-11 rounded-full shrink-0".to_string(),
                        author_pubkey: Some(primary_peer.clone()),
                    }
                }
                div { class: "flex-1 min-w-0",
                    div { class: "flex items-center justify-between gap-2 mb-0.5",
                        div { class: "flex items-center gap-1 min-w-0",
                            if is_pinned {
                                PinIcon { class: "w-3 h-3 text-blue-500 shrink-0".to_string(), filled: true }
                            }
                            p { class: "font-semibold text-sm text-foreground truncate", "{display_name}" }
                            if is_muted {
                                VolumeXIcon { class: "w-3 h-3 text-muted-foreground shrink-0".to_string() }
                            }
                        }
                        if !time_ago.is_empty() {
                            span { class: "text-[11px] text-muted-foreground shrink-0", "{time_ago}" }
                        }
                    }
                    if !draft_text.trim().is_empty() {
                        p { class: "text-xs truncate",
                            span { class: "font-semibold text-amber-600 dark:text-amber-400", "Draft: " }
                            span { class: "text-muted-foreground", "{draft_text}" }
                        }
                    } else {
                        p { class: "text-xs text-muted-foreground truncate", "{preview}" }
                    }
                }

                div { class: "flex items-center gap-1 shrink-0",
                    if conversation.unread_count > 0 {
                        span {
                            class: if is_muted {
                                "min-w-[20px] h-5 px-1.5 rounded-full bg-muted text-muted-foreground text-[10px] font-bold flex items-center justify-center"
                            } else {
                                "min-w-[20px] h-5 px-1.5 rounded-full bg-blue-500 text-white text-[10px] font-bold flex items-center justify-center"
                            },
                            "{conversation.unread_count}"
                        }
                    }
                    button {
                        r#type: "button",
                        aria_label: "Conversation actions",
                        class: "p-1 rounded-full text-muted-foreground hover:text-foreground hover:bg-background/80 opacity-80 sm:opacity-0 sm:group-hover:opacity-100 focus:opacity-100 transition cursor-pointer",
                        onclick: move |e| {
                            e.stop_propagation();
                            let next = !*show_menu.peek();
                            show_menu.set(next);
                        },
                        MoreHorizontalIcon { class: "w-4 h-4".to_string() }
                    }
                }
            }

            if *show_menu.read() {
                PopoverBackdrop {
                    on_close: move |_| show_menu.set(false),
                    z_class: "z-30".to_string(),
                }
                div {
                    class: "absolute right-3 top-11 z-40 w-44 rounded-2xl border border-border bg-card/95 backdrop-blur-xl shadow-xl py-1 text-xs",
                    onclick: move |e| e.stop_propagation(),
                    button {
                        r#type: "button",
                        class: "w-full px-3 py-2 text-left hover:bg-accent flex items-center gap-2 text-foreground cursor-pointer",
                        onclick: move |_| {
                            dms::toggle_pin_room(&conv_key_pin);
                            show_menu.set(false);
                        },
                        PinIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string(), filled: is_pinned }
                        if is_pinned { "Unpin" } else { "Pin to top" }
                    }
                    button {
                        r#type: "button",
                        class: "w-full px-3 py-2 text-left hover:bg-accent flex items-center gap-2 text-foreground cursor-pointer",
                        onclick: move |_| {
                            dms::mark_conversation_read(&conv_key_read);
                            show_menu.set(false);
                        },
                        CheckIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                        "Mark read"
                    }
                    button {
                        r#type: "button",
                        class: "w-full px-3 py-2 text-left hover:bg-accent flex items-center gap-2 text-foreground cursor-pointer",
                        onclick: move |_| {
                            dms::toggle_mute_room(&conv_key_mute);
                            show_menu.set(false);
                        },
                        if is_muted {
                            VolumeIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                        } else {
                            VolumeXIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                        }
                        if is_muted { "Unmute" } else { "Mute" }
                    }
                    button {
                        r#type: "button",
                        class: "w-full px-3 py-2 text-left hover:bg-accent flex items-center gap-2 text-foreground cursor-pointer",
                        onclick: move |_| {
                            dms::toggle_archive_room(&conv_key_archive);
                            show_menu.set(false);
                        },
                        EyeOffIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                        if is_archived { "Unarchive" } else { "Archive" }
                    }
                    if !is_group {
                        Link {
                            to: Route::AddressViewer {
                                address: crate::utils::nips::nip19_urls::profile_route_id(&primary_peer),
                            },
                            class: "w-full px-3 py-2 text-left hover:bg-accent flex items-center gap-2 text-foreground",
                            onclick: move |_| show_menu.set(false),
                            InfoIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                            "View profile"
                        }
                        button {
                            r#type: "button",
                            class: "w-full px-3 py-2 text-left hover:bg-destructive/10 text-destructive flex items-center gap-2 cursor-pointer",
                            onclick: move |_| {
                                show_menu.set(false);
                                on_report.call(());
                            },
                            FlagIcon { class: "w-3.5 h-3.5".to_string() }
                            "Block & Report"
                        }
                    }
                }
            }
        }
    }
}
