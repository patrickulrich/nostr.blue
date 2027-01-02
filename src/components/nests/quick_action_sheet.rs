//! Quick action sheet for Nest cards (long-press, right-click, or 3-dot trigger).
//!
//! Actions: Share room link, Copy naddr, Open host profile, Edit room (host),
//! Report room, Block host, Delete room (host).

use crate::components::icons::{
    CopyIcon, EditIcon, FlagIcon, ShareIcon, TrashIcon, UserIcon, XCircleIcon,
};
use crate::components::{ReportModal, Sheet, SheetContent, SheetSide};
use crate::platform::clipboard::copy_to_clipboard;
use crate::routes::Route;
use crate::stores::auth_store;
use crate::stores::ui::notices::{self, NoticeLevel, UserNotice};
use crate::utils::nips::nip19_urls::profile_route_id;
use crate::utils::nips::nip53::MeetingSpace;
use dioxus::prelude::*;
use nostr_sdk::prelude::*;

#[derive(Props, Clone, PartialEq)]
pub struct NestQuickActionSheetProps {
    pub space: MeetingSpace,
    pub on_close: EventHandler<()>,
}

#[component]
pub fn NestQuickActionSheet(props: NestQuickActionSheetProps) -> Element {
    let mut show_report = use_signal(|| false);
    let naddr_uri = format!("nostr:{}", props.space.naddr);
    let room_name = props.space.room_name.clone();
    let my_pubkey = auth_store::get_pubkey();
    let is_author = my_pubkey
        .as_deref()
        .is_some_and(|pk| props.space.is_host(pk));
    let host_pk = props.space.pubkey.clone();
    let space_pk = props.space.pubkey.clone();
    let space_d_tag = props.space.d_tag.clone();
    let space_relays = props.space.relays.clone();
    let edit_naddr = props.space.naddr.clone();

    let handle_share = {
        let uri = naddr_uri.clone();
        let name = room_name.clone();
        move |_| {
            let text = if name.is_empty() {
                uri.clone()
            } else {
                format!("{name} — {uri}")
            };
            spawn(async move {
                match copy_to_clipboard(&text).await {
                    Ok(()) => {
                        notices::push_notice(UserNotice::General {
                            level: NoticeLevel::Success,
                            title: "Copied room link".to_string(),
                            body: "Share link copied to clipboard.".to_string(),
                        });
                    }
                    Err(e) => log::warn!("Failed to copy room link: {e}"),
                }
            });
            props.on_close.call(());
        }
    };

    let handle_copy_link = {
        let uri = naddr_uri.clone();
        move |_| {
            let uri = uri.clone();
            spawn(async move {
                match copy_to_clipboard(&uri).await {
                    Ok(()) => {
                        notices::push_notice(UserNotice::General {
                            level: NoticeLevel::Success,
                            title: "Copied naddr".to_string(),
                            body: "Room address copied to clipboard.".to_string(),
                        });
                    }
                    Err(e) => log::warn!("Failed to copy link: {e}"),
                }
            });
            props.on_close.call(());
        }
    };

    let handle_block_host = {
        let pk = host_pk.clone();
        move |_| {
            let pk = pk.clone();
            spawn(async move {
                match crate::stores::nostr_client::block_user(pk).await {
                    Ok(()) => {
                        notices::push_notice(UserNotice::General {
                            level: NoticeLevel::Info,
                            title: "Host blocked".to_string(),
                            body: "Rooms from this host will be hidden.".to_string(),
                        });
                    }
                    Err(e) => log::warn!("Failed to block user: {e}"),
                }
            });
            props.on_close.call(());
        }
    };

    let handle_delete_room = {
        let ms_pubkey = space_pk.clone();
        let ms_d_tag = space_d_tag.clone();
        let relays = space_relays.clone();
        move |_| {
            let ms_pubkey = ms_pubkey.clone();
            let ms_d_tag = ms_d_tag.clone();
            let relays = relays.clone();
            spawn(async move {
                let pk = match PublicKey::parse(&ms_pubkey) {
                    Ok(p) => p,
                    Err(e) => {
                        log::warn!("Cannot parse pubkey for delete: {e}");
                        return;
                    }
                };
                let coord = Coordinate::new(Kind::Custom(30312), pk).identifier(&ms_d_tag);
                let request = nostr::nips::nip09::EventDeletionRequest::new().coordinate(coord);
                let builder = request.into_event_builder();
                match crate::stores::publish_queue::enqueue_builder_to_relays_and_outbox(
                    builder,
                    crate::stores::publish_queue::types::QueueEventType::Other(
                        "nest-delete".to_string(),
                    ),
                    &relays,
                )
                .await
                {
                    Ok(_) => {
                        notices::push_notice(UserNotice::General {
                            level: NoticeLevel::Success,
                            title: "Room deleted".to_string(),
                            body: "Deletion event queued for relays.".to_string(),
                        });
                    }
                    Err(e) => {
                        log::warn!("Failed to delete room: {e}");
                        notices::push_notice(UserNotice::General {
                            level: NoticeLevel::Error,
                            title: "Delete failed".to_string(),
                            body: e,
                        });
                    }
                }
            });
            props.on_close.call(());
        }
    };

    rsx! {
        Sheet {
            open: true,
            on_open_change: move |open: bool| {
                if !open {
                    props.on_close.call(());
                }
            },
            SheetContent {
                side: SheetSide::Bottom,
                class: "p-0 max-h-[80dvh] flex flex-col".to_string(),
                aria_label: "Nest room quick actions",
                div { class: "p-4 space-y-1 overflow-y-auto scrollbar-styled",
                    div { class: "pb-3 mb-2 border-b border-border",
                        p { class: "text-sm font-semibold truncate", "{room_name}" }
                        p { class: "text-xs text-muted-foreground truncate", "Quick actions" }
                    }
                    button {
                        r#type: "button",
                        class: "w-full flex items-center gap-3 px-3 py-2.5 rounded-xl hover:bg-accent transition text-left cursor-pointer",
                        onclick: handle_share,
                        ShareIcon { class: "w-4 h-4 shrink-0 text-muted-foreground".to_string() }
                        span { class: "text-sm", "Share room link" }
                    }
                    button {
                        r#type: "button",
                        class: "w-full flex items-center gap-3 px-3 py-2.5 rounded-xl hover:bg-accent transition text-left cursor-pointer",
                        onclick: handle_copy_link,
                        CopyIcon { class: "w-4 h-4 shrink-0 text-muted-foreground".to_string() }
                        span { class: "text-sm", "Copy naddr" }
                    }
                    Link {
                        to: Route::AddressViewer { address: profile_route_id(&host_pk) },
                        onclick: move |_| props.on_close.call(()),
                        class: "w-full flex items-center gap-3 px-3 py-2.5 rounded-xl hover:bg-accent transition text-left",
                        UserIcon { class: "w-4 h-4 shrink-0 text-muted-foreground".to_string() }
                        span { class: "text-sm", "Open host profile" }
                    }
                    if is_author {
                        Link {
                            to: Route::NestCreate { naddr: Some(edit_naddr) },
                            onclick: move |_| props.on_close.call(()),
                            class: "w-full flex items-center gap-3 px-3 py-2.5 rounded-xl hover:bg-accent transition text-left",
                            EditIcon { class: "w-4 h-4 shrink-0 text-muted-foreground".to_string() }
                            span { class: "text-sm", "Edit room" }
                        }
                        button {
                            r#type: "button",
                            class: "w-full flex items-center gap-3 px-3 py-2.5 rounded-xl hover:bg-destructive/10 transition text-left text-destructive cursor-pointer",
                            onclick: handle_delete_room,
                            TrashIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { class: "text-sm", "Delete room" }
                        }
                    } else {
                        button {
                            r#type: "button",
                            class: "w-full flex items-center gap-3 px-3 py-2.5 rounded-xl hover:bg-accent transition text-left text-muted-foreground hover:text-destructive cursor-pointer",
                            onclick: move |_| show_report.set(true),
                            FlagIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { class: "text-sm", "Report room" }
                        }
                        button {
                            r#type: "button",
                            class: "w-full flex items-center gap-3 px-3 py-2.5 rounded-xl hover:bg-destructive/10 transition text-left text-destructive cursor-pointer",
                            onclick: handle_block_host,
                            XCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { class: "text-sm", "Block host" }
                        }
                    }
                }
            }
        }
        if *show_report.read() {
            ReportModal {
                event_id: props.space.event_id.clone(),
                author_pubkey: props.space.pubkey.clone(),
                on_close: move |_| {
                    show_report.set(false);
                    props.on_close.call(());
                },
            }
        }
    }
}
