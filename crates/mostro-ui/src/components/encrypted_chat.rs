//! Conversational End-to-End Encrypted Mostro Chat component.
//!
//! Shared across Counterparty Trade Chat, Solver / Serbero Dispute Chat, and
//! read-only Observer Mode chat. Features:
//! - Semantic [`ChatSenderRole`] pills & aligned conversational bubbles
//!   (`You` right-aligned primary, `Counterparty` left-aligned card, `Solver` /
//!   `Serbero AI` violet/sky, `Buyer` / `Seller` emerald/amber).
//! - `ChatTimeline` bottom-anchored auto-scroll + `"Jump to latest"` pill.
//! - 1-click Copy button on every message bubble.
//! - Bounded inline decrypted image thumbnails (`image/png|jpeg|webp|gif` ONLY)
//!   with `open_lightbox` + clean `revoke_object_url` on unmount.
//! - Unified `25 MiB` (`MAX_ATTACHMENT_BYTES`) file cap & safe MIME allowlist.

use crate::components::chat::timeline::ChatTimeline;
use crate::components::icons::{CheckIcon, CopyIcon, FileIcon, LockIcon, SendIcon, SpinnerIcon};
use crate::components::mostro::attachment_download::InlineAttachmentPreview;
use crate::hooks::{use_file_picker, FilePicked, FileSpec};
use crate::stores::mostro::chat_log::ChatMsg;
use crate::stores::mostro::i18n;
use crate::utils::validation::safe_external_href;
use dioxus::prelude::*;
use nostrblue_mostro::encrypted_attachment::MAX_ATTACHMENT_BYTES;

/// Unified chat attachment limits matching `crates/mostro/src/encrypted_attachment.rs`.
pub const ATTACHMENT_SPEC: FileSpec = FileSpec {
    accept: "image/png,image/jpeg,image/webp,image/gif,application/pdf,text/plain,.png,.jpg,.jpeg,.webp,.gif,.pdf,.txt,.csv,.json",
    max_bytes: MAX_ATTACHMENT_BYTES,
};

/// Semantic participant role rendered as a badge on conversational bubbles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatSenderRole {
    You,
    Counterparty,
    Solver,
    SerberoAi,
    Buyer,
    Seller,
}

impl ChatSenderRole {
    pub fn label(self) -> &'static str {
        match self {
            Self::You => "You",
            Self::Counterparty => "Counterparty",
            Self::Solver => "Solver",
            Self::SerberoAi => "Serbero AI",
            Self::Buyer => "Buyer",
            Self::Seller => "Seller",
        }
    }

    fn display_label(self) -> String {
        match self {
            Self::Counterparty => i18n::tr("mostro.counterparty"),
            other => other.label().to_string(),
        }
    }

    pub fn pill_class(self) -> &'static str {
        match self {
            Self::You => "bg-primary/15 text-primary",
            Self::Counterparty => "bg-muted text-foreground/85",
            Self::Solver => "bg-violet-500/15 text-violet-700 dark:text-violet-300",
            Self::SerberoAi => "bg-sky-500/15 text-sky-700 dark:text-sky-300",
            Self::Buyer => "bg-emerald-500/15 text-emerald-700 dark:text-emerald-300",
            Self::Seller => "bg-amber-500/15 text-amber-700 dark:text-amber-300",
        }
    }
}

/// Which chat this is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatFlavor {
    /// With the other side of a trade.
    Trade,
    /// With the solver of a dispute.
    Dispute,
    /// Read-only observer transcript of buyer↔seller chat during dispute resolution.
    Observer,
}

impl ChatFlavor {
    fn title(self) -> &'static str {
        match self {
            Self::Trade => "Chat",
            Self::Dispute => "Dispute Chat (Solver)",
            Self::Observer => "Observer Trade Chat (Read-Only)",
        }
    }

    fn display_title(self) -> String {
        match self {
            Self::Trade => i18n::tr("mostro.chat"),
            other => other.title().to_string(),
        }
    }

    fn border_class(self) -> &'static str {
        match self {
            Self::Trade => "border-border",
            Self::Dispute => "border-amber-500/35",
            Self::Observer => "border-violet-500/35",
        }
    }

    fn locked_text(self) -> &'static str {
        match self {
            Self::Trade => {
                "Chat will unlock automatically once the trade is active and counterparty is revealed."
            }
            Self::Dispute => "Dispute chat will unlock once a solver is assigned.",
            Self::Observer => "Waiting for a party to share the read-only trade chat key.",
        }
    }

    fn display_locked_text(self) -> String {
        match self {
            Self::Trade => i18n::tr("mostro.chat_locked"),
            other => other.locked_text().to_string(),
        }
    }

    fn empty_text(self) -> &'static str {
        match self {
            Self::Trade => "No messages yet",
            Self::Dispute => "No dispute messages yet",
            Self::Observer => "No trade messages observed yet",
        }
    }

    fn display_empty_text(self) -> String {
        match self {
            Self::Trade => i18n::tr("mostro.no_messages"),
            other => other.empty_text().to_string(),
        }
    }

    fn empty_subtitle(self) -> &'static str {
        match self {
            Self::Trade => "Messages and payment proofs here are end-to-end encrypted via NIP-44.",
            Self::Dispute => "Share payment proofs and context privately with the assigned solver.",
            Self::Observer => "Buyer and seller messages decrypt locally in read-only mode.",
        }
    }
}

fn resolve_sender_role(
    msg: &ChatMsg,
    flavor: ChatFlavor,
    is_serbero: bool,
    buyer_pubkey: Option<&str>,
    seller_pubkey: Option<&str>,
    peer_role_override: Option<ChatSenderRole>,
) -> ChatSenderRole {
    if flavor == ChatFlavor::Observer {
        if buyer_pubkey.is_some_and(|pk| pk.eq_ignore_ascii_case(&msg.sender_hex)) {
            return ChatSenderRole::Buyer;
        }
        if seller_pubkey.is_some_and(|pk| pk.eq_ignore_ascii_case(&msg.sender_hex)) {
            return ChatSenderRole::Seller;
        }
        return ChatSenderRole::Counterparty;
    }
    if msg.is_me {
        return ChatSenderRole::You;
    }
    if let Some(override_role) = peer_role_override {
        return override_role;
    }
    match flavor {
        ChatFlavor::Trade => ChatSenderRole::Counterparty,
        ChatFlavor::Dispute => {
            if is_serbero {
                ChatSenderRole::SerberoAi
            } else {
                ChatSenderRole::Solver
            }
        }
        ChatFlavor::Observer => ChatSenderRole::Counterparty,
    }
}

#[component]
fn ChatBubble(
    msg: ChatMsg,
    role: ChatSenderRole,
    shared_key_hex: Option<String>,
) -> Element {
    let mut copied = use_signal(|| false);
    let align_right = role == ChatSenderRole::You;
    let bubble_cls = match role {
        ChatSenderRole::You => {
            "bg-primary text-primary-foreground rounded-2xl rounded-tr-sm px-3.5 py-2.5 shadow-xs"
        }
        ChatSenderRole::SerberoAi => {
            "bg-sky-500/10 border border-sky-500/25 text-foreground rounded-2xl rounded-tl-sm px-3.5 py-2.5"
        }
        ChatSenderRole::Solver => {
            "bg-violet-500/10 border border-violet-500/25 text-foreground rounded-2xl rounded-tl-sm px-3.5 py-2.5"
        }
        ChatSenderRole::Buyer => {
            "bg-emerald-500/10 border border-emerald-500/25 text-foreground rounded-2xl rounded-tl-sm px-3.5 py-2.5"
        }
        ChatSenderRole::Seller => {
            "bg-amber-500/10 border border-amber-500/25 text-foreground rounded-2xl rounded-tl-sm px-3.5 py-2.5"
        }
        ChatSenderRole::Counterparty => {
            "bg-muted/70 border border-border/70 text-foreground rounded-2xl rounded-tl-sm px-3.5 py-2.5"
        }
    };

    let content_for_copy = msg.content.clone();
    let has_text = !msg.content.trim().is_empty();

    rsx! {
        div {
            class: if align_right {
                "flex flex-col items-end space-y-1"
            } else {
                "flex flex-col items-start space-y-1"
            },
            // Role pill + timestamp + 1-click Copy action
            div { class: "flex items-center gap-1.5 px-1 text-[11px] text-muted-foreground",
                span { class: "px-1.5 py-0.5 rounded-full text-[10px] font-semibold {role.pill_class()}",
                    {role.display_label()}
                }
                span { class: "tabular-nums",
                    {crate::utils::time::format_time_ago(msg.timestamp as u64)}
                }
                if has_text {
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-0.5 px-1.5 py-0.5 rounded-md hover:bg-accent hover:text-foreground transition cursor-pointer",
                        title: "Copy message text",
                        aria_label: "Copy message",
                        onclick: move |_| {
                            let text = content_for_copy.clone();
                            spawn(async move {
                                if crate::platform::clipboard::copy_to_clipboard(&text)
                                    .await
                                    .is_ok()
                                {
                                    copied.set(true);
                                    crate::platform::timer::sleep_ms(1500).await;
                                    copied.set(false);
                                }
                            });
                        },
                        if *copied.read() {
                            CheckIcon { class: "w-3 h-3 text-emerald-500".to_string() }
                            span { class: "text-[10px] text-emerald-600 dark:text-emerald-400", {i18n::tr("common.copied")} }
                        } else {
                            CopyIcon { class: "w-3 h-3".to_string() }
                        }
                    }
                }
            }

            div { class: "max-w-[88%] sm:max-w-[82%] {bubble_cls}",
                if has_text {
                    p { class: "text-sm whitespace-pre-wrap break-words leading-relaxed",
                        "{msg.content}"
                    }
                }
                for att in msg.attachments.iter() {
                    if shared_key_hex.is_some() || att.key.as_deref().is_some_and(|k| !k.trim().is_empty()) {
                        InlineAttachmentPreview {
                            key: "{att.blossom_url}-{att.nonce}",
                            att: att.clone(),
                            shared_key_hex: shared_key_hex.clone().unwrap_or_default(),
                            is_me: align_right,
                        }
                    } else {
                        div {
                            key: "{att.blossom_url}-{att.nonce}",
                            class: "mt-1.5 p-2 rounded-lg bg-background/60 border border-border text-xs",
                            p { class: "text-muted-foreground",
                                "{att.mime_type} ({crate::utils::format::format_bytes(att.original_size as usize)})"
                            }
                            if let Some(href) = safe_external_href(&att.blossom_url) {
                                a {
                                    class: "text-primary hover:underline",
                                    href: "{href}",
                                    target: "_blank",
                                    rel: "noopener noreferrer",
                                    {i18n::tr("mostro.download_encrypted")}
                                }
                            } else {
                                span { class: "text-muted-foreground", "Encrypted attachment" }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Conversational E2E Mostro chat component.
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
    /// Stable scope key for `ChatTimeline` auto-scroll resets on room switches.
    #[props(default)]
    room_key: Option<String>,
    /// True when the assigned solver in `ChatFlavor::Dispute` is Serbero AI.
    #[props(default = false)]
    is_serbero: bool,
    /// Optional buyer/seller pubkeys for `ChatFlavor::Observer` role badges.
    #[props(default)]
    buyer_pubkey: Option<String>,
    #[props(default)]
    seller_pubkey: Option<String>,
    /// Optional explicit role badge for non-self messages (e.g. `Buyer` /
    /// `Seller` inside the Solver workbench dispute chat panes, `H20`).
    #[props(default)]
    peer_role_override: Option<ChatSenderRole>,
    /// True when an encrypted attachment uploaded to Blossom but DM delivery
    /// failed and can be retried without re-uploading (`M21`).
    #[props(default = false)]
    has_pending_attachment: bool,
    /// Callback to retry sending a staged attachment DM without re-uploading (`M21`).
    #[props(default)]
    on_retry_attachment: Option<EventHandler<()>>,
    /// Show bottom text/file composer bar (`false` for read-only Observer Mode).
    #[props(default = true)]
    show_composer: bool,
) -> Element {
    let mut input = use_signal(String::new);
    let local_error = use_signal(|| Option::<String>::None);
    let picker = use_file_picker();
    let container_id = use_hook(|| format!("nb-mostro-chat-{}", uuid::Uuid::new_v4()));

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
    let heading = title_override.unwrap_or_else(|| flavor.display_title());
    let effective_room_key = room_key.unwrap_or_else(|| format!("{flavor:?}-{}", flavor.title()));
    let msg_count = messages.len();

    rsx! {
        div { class: "bg-card border {flavor.border_class()} rounded-2xl flex flex-col h-[440px] lg:h-[calc(100vh-14rem)] min-h-[360px] overflow-hidden",
            // Header
            div { class: "px-4 py-3 border-b border-border/70 flex items-center justify-between gap-2 shrink-0",
                div { class: "flex items-center gap-2 min-w-0",
                    LockIcon { class: "w-3.5 h-3.5 text-primary shrink-0".to_string() }
                    h3 { class: "text-sm font-semibold text-foreground truncate", "{heading}" }
                }
                if let Some(badge) = header_badge.as_deref() {
                    span { class: "text-[11px] font-medium px-2 py-0.5 rounded-full bg-muted text-muted-foreground shrink-0",
                        "{badge}"
                    }
                }
            }

            // Locked notice
            if locked {
                div { class: "px-4 py-2.5 bg-muted/40 border-b border-border/60 text-xs text-muted-foreground shrink-0",
                    {flavor.display_locked_text()}
                }
            }

            // Bottom-anchored conversational timeline with auto-scroll & Jump to latest pill
            div { class: "flex-1 min-h-0 flex flex-col",
                ChatTimeline {
                    container_id: container_id.clone(),
                    room_key: effective_room_key,
                    message_count: msg_count,
                    empty_title: flavor.display_empty_text(),
                    empty_subtitle: flavor.empty_subtitle().to_string(),
                    div { class: "px-3.5 py-3 space-y-3",
                        for (idx, msg) in messages.iter().enumerate() {
                            {
                                let role = resolve_sender_role(
                                    msg,
                                    flavor,
                                    is_serbero,
                                    buyer_pubkey.as_deref(),
                                    seller_pubkey.as_deref(),
                                    peer_role_override,
                                );
                                rsx! {
                                    ChatBubble {
                                        key: "{msg.timestamp}-{msg.sender_hex}-{idx}",
                                        msg: msg.clone(),
                                        role,
                                        shared_key_hex: shared_key_hex.clone(),
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Inline upload / validation error (plus 1-click DM retry when blob is already uploaded)
            if let Some(reason) = active_error.as_ref() {
                div { class: "px-3.5 py-1.5 bg-destructive/10 border-t border-destructive/25 text-xs text-destructive flex items-center justify-between gap-2 shrink-0",
                    span { class: "min-w-0 break-words", "{reason}" }
                    if has_pending_attachment {
                        if let Some(on_retry) = on_retry_attachment {
                            button {
                                r#type: "button",
                                class: "px-2 py-0.5 rounded-md bg-destructive text-destructive-foreground font-semibold text-[11px] hover:bg-destructive/90 transition disabled:opacity-50 cursor-pointer shrink-0",
                                disabled: uploading,
                                onclick: move |_| on_retry.call(()),
                                "Retry Send"
                            }
                        }
                    }
                }
            }

            // Composer bar
            if show_composer {
                div { class: "p-3 border-t border-border/70 bg-card flex items-center gap-2 shrink-0",
                    input {
                        id: "{picker.input_id()}",
                        class: "hidden",
                        r#type: "file",
                        accept: "{ATTACHMENT_SPEC.accept}",
                        onchange: move |_| picker.take_input(ATTACHMENT_SPEC, picked),
                    }
                    button {
                        class: "p-2 rounded-xl border border-border text-muted-foreground hover:text-foreground hover:bg-accent transition disabled:opacity-50 cursor-pointer shrink-0",
                        r#type: "button",
                        disabled: locked || uploading,
                        title: "Attach encrypted receipt or file (max 25 MB)",
                        "aria-label": "Attach file",
                        onclick: move |_| picker.pick(ATTACHMENT_SPEC, picked),
                        if uploading {
                            SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                        } else {
                            FileIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                    input {
                        class: "flex-1 px-3 py-2 border border-border rounded-xl bg-background text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40 disabled:opacity-50",
                        r#type: "text",
                        placeholder: if uploading {
                            "Encrypting & uploading…"
                        } else if locked {
                            "Chat locked"
                        } else {
                            "Write an encrypted message…"
                        },
                        disabled: locked || uploading,
                        value: "{input}",
                        oninput: move |event| input.set(event.value()),
                        onkeydown: move |event: KeyboardEvent| {
                            if event.key() == Key::Enter {
                                event.prevent_default();
                                send();
                            }
                        },
                    }
                    button {
                        class: "inline-flex items-center justify-center p-2 sm:px-3.5 sm:py-2 bg-primary text-primary-foreground rounded-xl text-sm font-semibold hover:bg-primary/90 transition disabled:opacity-50 cursor-pointer shrink-0",
                        r#type: "button",
                        aria_label: "Send message",
                        disabled: locked || uploading || input.read().trim().is_empty(),
                        onclick: move |_| send(),
                        SendIcon { class: "w-4 h-4 sm:hidden".to_string() }
                        span { class: "hidden sm:inline", "Send" }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flavors_and_sender_roles_are_distinct_and_attachment_limit_is_25mib() {
        assert_eq!(ChatFlavor::Trade.title(), "Chat");
        assert_eq!(ChatFlavor::Dispute.title(), "Dispute Chat (Solver)");
        assert_ne!(ChatFlavor::Trade.locked_text(), ChatFlavor::Dispute.locked_text());
        assert_ne!(ChatFlavor::Trade.empty_text(), ChatFlavor::Dispute.empty_text());
        assert_eq!(ATTACHMENT_SPEC.max_bytes, 25 * 1024 * 1024);
        assert_eq!(ChatSenderRole::You.label(), "You");
        assert_eq!(ChatSenderRole::SerberoAi.label(), "Serbero AI");
        assert_eq!(ChatSenderRole::Buyer.label(), "Buyer");
        assert_eq!(ChatSenderRole::Seller.label(), "Seller");
    }
}
