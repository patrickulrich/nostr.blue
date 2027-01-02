//! Lazy-mounted modal dialogs bound to the active `/videos/verts` short,
//! including own-short deletion confirmation and Content Warning details.

use crate::components::icons::{AlertTriangleIcon, EyeOffIcon, TrashIcon};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::video::SaveToVideoListModal;
use crate::components::{Modal, ReplyComposer, ReportModal, ShareModal, ShareTarget, ZapModal};
use crate::utils::video_kinds::ParsedVideo;
use dioxus::prelude::*;
use nostr_sdk::prelude::Event;
use std::rc::Rc;

#[derive(Props, Clone, PartialEq)]
pub(crate) struct VertsModalsProps {
    pub active_event: Event,
    pub active_parsed: Option<Rc<ParsedVideo>>,
    pub active_author_pk: String,
    pub display_name: String,
    pub author_lud16: Option<String>,
    pub author_lud06: Option<String>,
    pub show_comment_composer: bool,
    pub show_zap_modal: bool,
    pub show_share_modal: bool,
    pub show_report_modal: bool,
    pub show_save_list_modal: bool,
    pub pending_delete_event: Option<Event>,
    pub deleting_short: bool,
    pub show_cw_details: bool,
    pub on_close_comment_composer: EventHandler<()>,
    pub on_comment_created: EventHandler<Event>,
    pub on_close_zap: EventHandler<()>,
    pub on_close_share: EventHandler<()>,
    pub on_close_report: EventHandler<()>,
    pub on_close_save_list: EventHandler<()>,
    pub on_cancel_delete: EventHandler<()>,
    pub on_confirm_delete: EventHandler<Event>,
    pub on_close_cw_details: EventHandler<()>,
}

#[component]
pub(crate) fn VertsModals(props: VertsModalsProps) -> Element {
    let ev = props.active_event;
    let nav = navigator();

    rsx! {
        if props.show_comment_composer {
            ReplyComposer {
                target: ev.clone(),
                root_event: None,
                on_close: move |_| props.on_close_comment_composer.call(()),
                on_success: move |new_comment: Event| props.on_comment_created.call(new_comment),
            }
        }
        if props.show_zap_modal {
            ZapModal {
                recipient_pubkey: props.active_author_pk.clone(),
                recipient_name: props.display_name.clone(),
                lud16: props.author_lud16.clone(),
                lud06: props.author_lud06.clone(),
                event_id: Some(ev.id.to_hex()),
                zap_splits: nostrblue_protocol::zap_splits::parse_zap_splits(ev.tags.as_slice()),
                zapraiser_target_sats: nostrblue_protocol::zap_splits::parse_zapraiser_sats(ev.tags.as_slice()),
                on_close: move |_| props.on_close_zap.call(()),
            }
        }
        if props.show_share_modal {
            ShareModal {
                target: ShareTarget::event(&ev, None),
                on_close: move |_| props.on_close_share.call(()),
            }
        }
        if props.show_report_modal {
            ReportModal {
                event_id: ev.id.to_hex(),
                author_pubkey: props.active_author_pk.clone(),
                blob_hashes: props
                    .active_parsed
                    .as_ref()
                    .and_then(|p| p.sha256.clone())
                    .into_iter()
                    .collect(),
                on_close: move |_| props.on_close_report.call(()),
            }
        }
        if props.show_save_list_modal {
            SaveToVideoListModal {
                event: ev.clone(),
                on_close: move |_| props.on_close_save_list.call(()),
            }
        }
        if let Some(del_ev) = props.pending_delete_event.clone() {
            Modal {
                open: true,
                size: ModalSize::Sm,
                on_close: move |_| props.on_cancel_delete.call(()),
                div { class: "p-5 space-y-4",
                    div { class: "flex items-center gap-2 text-destructive",
                        AlertTriangleIcon { class: "w-5 h-5".to_string() }
                        DialogTitle { class: "text-base font-semibold".to_string(), "Delete short?" }
                    }
                    p { class: "text-sm text-muted-foreground",
                        "This publishes a NIP-09 deletion request to your relays and removes the short from this feed. Relays may take a moment to honor deletion requests."
                    }
                    div { class: "flex items-center justify-end gap-2 pt-1",
                        button {
                            r#type: "button",
                            disabled: props.deleting_short,
                            class: "px-3.5 py-2 rounded-lg border border-border hover:bg-accent text-xs font-medium transition cursor-pointer",
                            onclick: move |_| props.on_cancel_delete.call(()),
                            "Cancel"
                        }
                        button {
                            r#type: "button",
                            disabled: props.deleting_short,
                            class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-lg bg-destructive text-destructive-foreground hover:bg-destructive/90 text-xs font-semibold transition cursor-pointer disabled:opacity-60",
                            onclick: move |_| props.on_confirm_delete.call(del_ev.clone()),
                            TrashIcon { class: "w-3.5 h-3.5".to_string() }
                            span { if props.deleting_short { "Deleting..." } else { "Delete" } }
                        }
                    }
                }
            }
        }
        if props.show_cw_details {
            {
                let cw_reason = props
                    .active_parsed
                    .as_ref()
                    .and_then(|p| p.content_warning.clone())
                    .flatten();
                let cw_labels: Vec<String> = props
                    .active_parsed
                    .as_ref()
                    .map(|p| p.content_warning_labels.clone())
                    .unwrap_or_default();
                rsx! {
                    Modal {
                        open: true,
                        size: ModalSize::Sm,
                        on_close: move |_| props.on_close_cw_details.call(()),
                        div { class: "p-5 space-y-4",
                            div { class: "flex items-center gap-2 text-amber-500",
                                EyeOffIcon { class: "w-5 h-5".to_string() }
                                DialogTitle { class: "text-base font-semibold".to_string(), "Content warning details" }
                            }
                            if let Some(reason) = cw_reason {
                                p { class: "text-sm text-foreground", "{reason}" }
                            }
                            if !cw_labels.is_empty() {
                                div { class: "flex flex-wrap gap-1.5",
                                    for lbl in cw_labels {
                                        span {
                                            key: "cwl-{lbl}",
                                            class: "px-2.5 py-1 rounded-full bg-amber-500/15 text-amber-600 dark:text-amber-300 text-xs font-medium",
                                            "{lbl}"
                                        }
                                    }
                                }
                            }
                            div { class: "flex items-center justify-between pt-2 border-t border-border",
                                button {
                                    r#type: "button",
                                    class: "text-xs font-medium text-primary hover:underline cursor-pointer",
                                    onclick: move |_| {
                                        props.on_close_cw_details.call(());
                                        nav.push(crate::route_paths::settings());
                                    },
                                    "Content Filter Settings"
                                }
                                button {
                                    r#type: "button",
                                    class: "px-3.5 py-1.5 rounded-lg bg-muted hover:bg-accent text-xs font-medium transition cursor-pointer",
                                    onclick: move |_| props.on_close_cw_details.call(()),
                                    "Close"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
