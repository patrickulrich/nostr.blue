//! A Mostro chat: with a trade's counterparty, or with a dispute's solver.
//! The messages come from elsewhere (the subscription hooks); this is the
//! list, the box to write in, and the way to attach a file.

use crate::components::mostro::attachment_download::AttachmentDownloadButton;
use crate::hooks::{use_file_picker, FilePicked, FileSpec};
use crate::stores::mostro::chat_log::ChatMsg;
use crate::utils::validation::safe_external_href;
use dioxus::prelude::*;

/// What a chat attachment may be.
pub const ATTACHMENT_SPEC: FileSpec = FileSpec {
    accept: "image/*,video/*,audio/*,.pdf,.doc,.docx,.txt,.zip",
    max_bytes: 25 * 1024 * 1024,
};

const SENDER_COLORS: &[&str] = &[
    "text-red-500",
    "text-orange-500",
    "text-amber-500",
    "text-lime-500",
    "text-green-500",
    "text-teal-500",
    "text-cyan-500",
    "text-blue-500",
    "text-indigo-500",
    "text-violet-500",
    "text-purple-500",
    "text-pink-500",
];

/// A sender's colour follows from their key, so the same sender reads the
/// same on every device.
fn sender_color(pubkey: &str) -> &'static str {
    let hash = pubkey.bytes().fold(0u32, |acc, byte| acc.wrapping_add(byte as u32));
    SENDER_COLORS[(hash as usize) % SENDER_COLORS.len()]
}

/// Which chat this is. The words and the colour differ; nothing else does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatFlavor {
    /// With the other side of a trade.
    Trade,
    /// With the solver of a dispute.
    Dispute,
}

impl ChatFlavor {
    fn title(self) -> &'static str {
        match self {
            Self::Trade => "Chat",
            Self::Dispute => "Dispute Chat (Solver)",
        }
    }

    fn title_class(self) -> &'static str {
        match self {
            Self::Trade => "text-sm font-semibold mb-3",
            Self::Dispute => "text-sm font-semibold mb-3 text-amber-500",
        }
    }

    fn border_class(self) -> &'static str {
        match self {
            Self::Trade => "border-border",
            Self::Dispute => "border-amber-500/30",
        }
    }

    fn locked_text(self) -> &'static str {
        match self {
            Self::Trade => "Chat will be available once the trade is active and counterparty is revealed.",
            Self::Dispute => "Dispute chat will be available once a solver is assigned.",
        }
    }

    fn empty_text(self) -> &'static str {
        match self {
            Self::Trade => "No messages yet",
            Self::Dispute => "No dispute messages yet",
        }
    }

}

/// A Mostro chat. `messages` is the saved history; `on_send` a message typed
/// in; `on_upload_file` a file attached, as `(name, bytes, MIME type)`. While
/// `locked` nothing can be written. `shared_key_hex` is the hex ECDH key that
/// decrypts attachments on download; without it a download opens the blob as
/// it is, still encrypted.
#[component]
pub fn EncryptedChat(
    flavor: ChatFlavor,
    messages: Vec<ChatMsg>,
    locked: bool,
    on_send: EventHandler<String>,
    on_upload_file: EventHandler<(String, Vec<u8>, String)>,
    #[props(default)]
    shared_key_hex: Option<String>,
    #[props(default)]
    uploading: bool,
    #[props(default)]
    upload_error: Option<String>,
    #[props(default)]
    title_override: Option<String>,
    #[props(default)]
    header_badge: Option<String>,
) -> Element {
    let mut input = use_signal(String::new);
    let local_error = use_signal(|| Option::<String>::None);
    let picker = use_file_picker();

    // A file chosen, by either picker: hand it off to the async upload
    // handler; `props.uploading` reflects actual in-flight Blossom upload state.
    let picked = move |answer: FilePicked| {
        let mut local_error = local_error;
        match answer {
            Ok(file) => {
                local_error.set(None);
                on_upload_file.call((file.name, file.bytes, file.mime_type));
            }
            Err(reason) => local_error.set(Some(reason)),
        }
    };
    let send = move || {
        let mut input = input;
        let text = input.read().trim().to_string();
        if !text.is_empty() && !locked && !uploading {
            input.set(String::new());
            on_send.call(text);
        }
    };

    let active_error = upload_error.or_else(|| local_error.read().clone());
    let heading = title_override.as_deref().unwrap_or_else(|| flavor.title());

    rsx! {
        div { class: "p-4 bg-card border {flavor.border_class()} rounded-lg flex flex-col",
            div { class: "flex items-center justify-between gap-2 mb-3",
                h3 { class: "{flavor.title_class()} !mb-0", "{heading}" }
                if let Some(badge) = header_badge.as_deref() {
                    span { class: "text-[11px] font-medium px-2 py-0.5 rounded bg-muted text-muted-foreground",
                        "{badge}"
                    }
                }
            }
            if locked {
                p { class: "text-xs text-muted-foreground mb-3", "{flavor.locked_text()}" }
            }
            div { class: "max-h-72 overflow-y-auto scrollbar-styled space-y-2 mb-3",
                for msg in &messages {
                    {
                        // One's own messages are the page's colour; everyone else keeps theirs.
                        let color = if msg.is_me { "text-primary" } else { sender_color(&msg.sender_hex) };
                        let short = msg.sender_hex.get(..8).filter(|_| msg.sender_hex.is_char_boundary(8)).unwrap_or(&msg.sender_hex);
                        rsx! {
                            div { class: "text-sm",
                                span { class: "text-xs font-medium {color}", "{short}" }
                                span { class: "text-xs text-muted-foreground ml-2",
                                    {crate::utils::time::format_time_ago(msg.timestamp as u64)}
                                }
                                if !msg.content.is_empty() {
                                    p { class: "text-foreground mt-0.5 break-words", "{msg.content}" }
                                }
                                for att in &msg.attachments {
                                    div { class: "mt-1 p-2 bg-accent/50 rounded text-xs",
                                        p { class: "text-muted-foreground",
                                            "{att.mime_type} ({crate::utils::format::format_bytes(att.original_size as usize)})"
                                        }
                                        if let Some(key_hex) = shared_key_hex.as_ref() {
                                            // Decrypt on download.
                                            AttachmentDownloadButton {
                                                att: att.clone(),
                                                shared_key_hex: key_hex.clone(),
                                            }
                                        } else if let Some(href) = safe_external_href(&att.blossom_url) {
                                            a {
                                                class: "text-primary hover:underline",
                                                href: "{href}",
                                                target: "_blank",
                                                rel: "noopener noreferrer",
                                                "Download (encrypted)"
                                            }
                                        } else {
                                            span { class: "text-primary", "Download (encrypted)" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if messages.is_empty() {
                    p { class: "text-xs text-muted-foreground text-center py-4", "{flavor.empty_text()}" }
                }
            }
            if let Some(reason) = active_error.as_ref() {
                p { class: "text-xs text-red-500 mb-2", "{reason}" }
            }
            div { class: "flex gap-2",
                // The page's file input: `pick` clicks it on the web.
                input {
                    id: "{picker.input_id()}",
                    class: "hidden",
                    r#type: "file",
                    accept: "{ATTACHMENT_SPEC.accept}",
                    onchange: move |_| picker.take_input(ATTACHMENT_SPEC, picked),
                }
                input {
                    class: "flex-1 p-2 border border-border rounded-lg bg-background text-sm disabled:opacity-50",
                    r#type: "text",
                    placeholder: if uploading { "Uploading file..." } else if locked { "Locked" } else { "Type a message..." },
                    disabled: locked || uploading,
                    value: "{input}",
                    oninput: move |event| input.set(event.value()),
                    onkeydown: move |event: KeyboardEvent| {
                        if event.key() == Key::Enter {
                            send();
                        }
                    },
                }
                button {
                    class: "p-2 hover:bg-accent rounded-lg text-sm disabled:opacity-50",
                    r#type: "button",
                    disabled: locked || uploading,
                    title: "Attach file",
                    "aria-label": "Attach file",
                    onclick: move |_| picker.pick(ATTACHMENT_SPEC, picked),
                    if uploading {
                        span { class: "inline-block w-4 h-4 border-2 border-current border-t-transparent rounded-full animate-spin text-muted-foreground" }
                    } else {
                        crate::components::icons::FileIcon { class: "w-4 h-4".to_string() }
                    }
                }
                button {
                    class: "px-3 py-2 bg-primary text-primary-foreground rounded-lg text-sm disabled:opacity-50",
                    r#type: "button",
                    disabled: locked || uploading || input.read().trim().is_empty(),
                    onclick: move |_| send(),
                    "Send"
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The two chats differ in their words only where the user can tell them
    /// apart: the title, the frame, what being locked means, and the empty
    /// list.
    #[test]
    fn the_flavors_name_themselves() {
        assert_eq!(ChatFlavor::Trade.title(), "Chat");
        assert_eq!(ChatFlavor::Dispute.title(), "Dispute Chat (Solver)");
        assert_ne!(ChatFlavor::Trade.locked_text(), ChatFlavor::Dispute.locked_text());
        assert_ne!(ChatFlavor::Trade.empty_text(), ChatFlavor::Dispute.empty_text());
        // A sender keeps one colour, whatever it is.
        assert_eq!(sender_color("abc"), sender_color("abc"));
    }
}
