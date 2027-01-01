//! In-room Nest metadata & roster editor sheet (`EditNestSheet`).
//!
//! Lets the room host edit title, summary, cover image, `#t` topics, and
//! speaker/admin roles — or close the room — without navigating away or
//! interrupting live MoQ audio.

use crate::components::composer::{ComposerField, ComposerTagChips};
use crate::components::icons::{
    CrownIcon, MicrophoneIcon, ShieldIcon, TrashIcon, XIcon,
};
use crate::components::{ConfirmModal, MediaUploader, Sheet, SheetContent, SheetSide, UserAvatar};
use crate::stores::nest_room_store::{self, NestRoomStateStoreExt, NEST_ROOM};
use crate::stores::profiles;
use crate::stores::ui::notices::{self, NoticeLevel, UserNotice};
use crate::utils::format::format_npub_short;
use crate::utils::nips::nip53::{rebuild_meeting_space_tags, MeetingSpace, RoomStatus};
use dioxus::prelude::*;
use nostr::event::{EventBuilder, Kind, Tag};

#[derive(Props, Clone, PartialEq)]
pub struct EditNestSheetProps {
    pub space: MeetingSpace,
    pub is_host: bool,
    pub on_close: EventHandler<()>,
    pub on_room_ended: EventHandler<()>,
}

#[component]
pub fn EditNestSheet(props: EditNestSheetProps) -> Element {
    let mut title = use_signal(|| props.space.room_name.clone());
    let mut summary = use_signal(|| props.space.summary.clone().unwrap_or_default());
    let mut image_url = use_signal(|| props.space.image.clone().unwrap_or_default());
    let hashtags = use_signal(|| props.space.hashtags.clone());
    let mut saving = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut show_end_confirm = use_signal(|| false);

    let space_for_save = props.space.clone();
    let on_close = props.on_close;
    let on_room_ended = props.on_room_ended;

    let handle_save = move |_| {
        if *saving.peek() {
            return;
        }
        let name_trimmed = title.read().trim().to_string();
        if name_trimmed.is_empty() {
            error.set(Some("Room name cannot be empty".to_string()));
            return;
        }
        saving.set(true);
        error.set(None);
        let ms = space_for_save.clone();
        let sum_trimmed = summary.read().trim().to_string();
        let img_trimmed = image_url.read().trim().to_string();
        let tags_list = hashtags.read().clone();
        let relays = NEST_ROOM.resolve().room_relays().peek().clone();
        spawn(async move {
            let mut updated = ms.clone();
            updated.room_name = name_trimmed;
            updated.summary = if sum_trimmed.is_empty() {
                None
            } else {
                Some(sum_trimmed)
            };
            updated.image = if img_trimmed.is_empty() {
                None
            } else {
                Some(img_trimmed)
            };
            updated.hashtags = tags_list;

            let tags: Vec<Tag> = rebuild_meeting_space_tags(&updated, updated.status);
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
                &relays,
            )
            .await
            {
                Ok(ev) => {
                    if let Ok(parsed) = crate::utils::nips::nip53::parse_meeting_space(&ev) {
                        nest_room_store::set_space(Some(parsed));
                    }
                    notices::push_notice(UserNotice::General {
                        level: NoticeLevel::Success,
                        title: "Room updated".to_string(),
                        body: "Your live room details have been published.".to_string(),
                    });
                    saving.set(false);
                    on_close.call(());
                }
                Err(e) => {
                    error.set(Some(format!("Failed to save room: {e}")));
                    saving.set(false);
                }
            }
        });
    };

    let space_for_end = props.space.clone();
    let handle_end_room = move |_| {
        show_end_confirm.set(false);
        let ms = space_for_end.clone();
        let relays = NEST_ROOM.resolve().room_relays().peek().clone();
        spawn(async move {
            let tags = rebuild_meeting_space_tags(&ms, RoomStatus::Closed);
            let ts = nostrblue_protocol::event::next_monotonic_created_at(
                ms.created_at,
                crate::platform::timestamp::now_secs(),
            );
            let builder = EventBuilder::new(Kind::Custom(30312), "")
                .tags(tags)
                .custom_created_at(ts);
            let _ = crate::stores::publish_queue::enqueue_builder_to_relays_and_outbox(
                builder,
                crate::stores::publish_queue::types::QueueEventType::Other("nest".to_string()),
                &relays,
            )
            .await;
            on_close.call(());
            on_room_ended.call(());
        });
    };

    let roster_providers: Vec<_> = props
        .space
        .providers
        .iter()
        .filter(|p| {
            matches!(
                p.role.as_deref().map(|r| r.to_ascii_lowercase()).as_deref(),
                Some("host") | Some("admin") | Some("speaker")
            )
        })
        .cloned()
        .collect();

    rsx! {
        Sheet {
            open: true,
            on_open_change: move |open: bool| {
                if !open {
                    props.on_close.call(());
                }
            },
            SheetContent {
                side: SheetSide::Right,
                class: "p-0 w-full max-w-md flex flex-col max-h-dvh".to_string(),
                aria_label: "Edit Nest Room",
                div { class: "px-5 py-4 border-b border-border flex items-center justify-between shrink-0",
                    div {
                        h2 { class: "text-base font-bold text-foreground", "Room Settings" }
                        p { class: "text-xs text-muted-foreground", "Edits apply live without interrupting audio" }
                    }
                    button {
                        r#type: "button",
                        aria_label: "Close room settings",
                        class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                        onclick: move |_| props.on_close.call(()),
                        XIcon { class: "w-4 h-4".to_string() }
                    }
                }

                div { class: "flex-1 overflow-y-auto scrollbar-styled p-5 space-y-5",
                    if let Some(ref err) = *error.read() {
                        div { class: "p-3 rounded-xl bg-destructive/10 border border-destructive/25 text-destructive text-xs",
                            "{err}"
                        }
                    }

                    ComposerField { label: "Room Name".to_string(), required: true,
                        input {
                            r#type: "text",
                            class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                            value: "{title}",
                            oninput: move |e| title.set(e.value()),
                        }
                    }

                    ComposerField { label: "Description".to_string(),
                        textarea {
                            rows: 3,
                            class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40 resize-none",
                            placeholder: "What is this room about?",
                            value: "{summary}",
                            oninput: move |e| summary.set(e.value()),
                        }
                    }

                    ComposerField { label: "Topics".to_string(),
                        ComposerTagChips {
                            tags: hashtags,
                            placeholder: "Add topics (bitcoin, nostr, dev)…".to_string(),
                            suggestions: vec!["nostr".into(), "bitcoin".into(), "music".into(), "tech".into(), "art".into()],
                        }
                    }

                    ComposerField { label: "Cover Image".to_string(),
                        div { class: "space-y-2",
                            if !image_url.read().trim().is_empty() {
                                div { class: "relative rounded-xl overflow-hidden border border-border aspect-[3/1]",
                                    img {
                                        src: "{image_url.read()}",
                                        class: "w-full h-full object-cover",
                                    }
                                    button {
                                        r#type: "button",
                                        aria_label: "Remove cover image",
                                        class: "absolute top-2 right-2 p-1.5 rounded-full bg-background/80 backdrop-blur-sm hover:bg-background text-foreground transition cursor-pointer",
                                        onclick: move |_| image_url.set(String::new()),
                                        TrashIcon { class: "w-3.5 h-3.5".to_string() }
                                    }
                                }
                            }
                            MediaUploader {
                                on_upload: move |url: String| image_url.set(url),
                                button_label: if image_url.read().trim().is_empty() {
                                    "Upload cover image".to_string()
                                } else {
                                    "Replace cover image".to_string()
                                },
                            }
                        }
                    }

                    if !roster_providers.is_empty() {
                        div { class: "space-y-2 pt-2 border-t border-border/60",
                            h3 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                "Stage & Moderators ({roster_providers.len()})"
                            }
                            div { class: "space-y-1.5",
                                for prov in &roster_providers {
                                    {
                                        let pk = prov.pubkey.clone();
                                        let role = prov.role.clone().unwrap_or_else(|| "speaker".to_string());
                                        let role_lc = role.to_ascii_lowercase();
                                        let is_owner = props.space.is_host(&pk);
                                        let meta = profiles::get_profile_tracked(&pk);
                                        if meta.is_none() {
                                            profiles::queue_profile_request(pk.clone());
                                        }
                                        let display_name = meta
                                            .as_ref()
                                            .and_then(|m| m.display_name.clone().or_else(|| m.name.clone()))
                                            .unwrap_or_else(|| format_npub_short(&pk));
                                        let pic = meta.and_then(|m| m.picture);
                                        let pk_for_demote = pk.clone();
                                        rsx! {
                                            div {
                                                key: "roster-{pk}",
                                                class: "flex items-center justify-between gap-2 px-3 py-2 rounded-xl bg-muted/40 border border-border/50",
                                                div { class: "flex items-center gap-2 min-w-0",
                                                    UserAvatar {
                                                        picture: pic,
                                                        name: display_name.clone(),
                                                        class: "w-7 h-7 rounded-full shrink-0".to_string(),
                                                        author_pubkey: Some(pk.clone()),
                                                    }
                                                    div { class: "min-w-0",
                                                        p { class: "text-xs font-medium text-foreground truncate", "{display_name}" }
                                                        p { class: "text-[11px] text-muted-foreground inline-flex items-center gap-1 capitalize",
                                                            if is_owner || role_lc == "host" {
                                                                CrownIcon { class: "w-3 h-3 text-amber-500".to_string() }
                                                                "Host"
                                                            } else if role_lc == "admin" {
                                                                ShieldIcon { class: "w-3 h-3 text-sky-500".to_string() }
                                                                "Admin"
                                                            } else {
                                                                MicrophoneIcon { class: "w-3 h-3 text-emerald-500".to_string() }
                                                                "Speaker"
                                                            }
                                                        }
                                                    }
                                                }
                                                if !is_owner && props.is_host {
                                                    button {
                                                        r#type: "button",
                                                        class: "text-xs px-2.5 py-1 rounded-lg text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer shrink-0",
                                                        onclick: move |_| {
                                                            let target = pk_for_demote.clone();
                                                            spawn(async move {
                                                                let ms_opt = NEST_ROOM.resolve().space().peek().clone();
                                                                if let Some(ms_cur) = ms_opt
                                                                    && let Ok(tags) = crate::utils::nips::nip53::rebuild_meeting_space_tags_with_role(&ms_cur, &target, "participant")
                                                                {
                                                                    let relays = NEST_ROOM.resolve().room_relays().peek().clone();
                                                                    let ts = nostrblue_protocol::event::next_monotonic_created_at(
                                                                        ms_cur.created_at,
                                                                        crate::platform::timestamp::now_secs(),
                                                                    );
                                                                    let builder = EventBuilder::new(Kind::Custom(30312), "")
                                                                        .tags(tags)
                                                                        .custom_created_at(ts);
                                                                    let _ = crate::stores::publish_queue::enqueue_builder_to_relays_and_outbox(
                                                                        builder,
                                                                        crate::stores::publish_queue::types::QueueEventType::Other("nest-role-update".to_string()),
                                                                        &relays,
                                                                    ).await;
                                                                }
                                                            });
                                                        },
                                                        "Demote"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    if props.is_host && props.space.status != RoomStatus::Closed {
                        div { class: "pt-4 border-t border-border/60",
                            button {
                                r#type: "button",
                                class: "w-full py-2.5 px-4 rounded-xl bg-destructive/10 text-destructive hover:bg-destructive/20 border border-destructive/25 text-sm font-semibold transition cursor-pointer",
                                onclick: move |_| show_end_confirm.set(true),
                                "End Audio Room"
                            }
                        }
                    }
                }

                div { class: "px-5 py-3.5 border-t border-border flex items-center justify-end gap-2 shrink-0 bg-card",
                    button {
                        r#type: "button",
                        class: "px-4 py-2 rounded-xl text-sm font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                        onclick: move |_| props.on_close.call(()),
                        "Cancel"
                    }
                    button {
                        r#type: "button",
                        disabled: *saving.read(),
                        class: "px-5 py-2 rounded-xl text-sm font-semibold bg-blue-500 hover:bg-blue-600 text-white transition disabled:opacity-50 cursor-pointer",
                        onclick: handle_save,
                        if *saving.read() { "Saving…" } else { "Save Changes" }
                    }
                }
            }
        }
        if *show_end_confirm.read() {
            ConfirmModal {
                title: "End this audio room?".to_string(),
                message: "This will mark the room as ended and disconnect all listeners and speakers.".to_string(),
                confirm_text: Some("End Room".to_string()),
                cancel_text: Some("Cancel".to_string()),
                on_confirm: handle_end_room,
                on_cancel: move |_| show_end_confirm.set(false),
            }
        }
    }
}
