//! Marmot / MLS (RFC 9420) encrypted group chat UI components.

use crate::hooks::{use_file_picker, FilePicked, FileSpec};
use crate::stores::social::marmot_store;
use crate::stores::{auth_store, profiles};
use crate::utils::{time, truncate_pubkey};
use dioxus::prelude::*;
use nostrblue_protocol::marmot::GroupLifecycle;
use nostrblue_protocol::marmot_media::{parse_imeta_tags, MarmotMediaAttachment};

const MARMOT_ATTACHMENT_SPEC: FileSpec = FileSpec {
    accept: "image/*,video/*,audio/*,.pdf,.doc,.docx,.txt,.zip",
    max_bytes: nostrblue_protocol::marmot_media::MAX_ENCRYPTED_MEDIA_BYTES,
};

/// Sidebar panel showing KeyPackage status, pending Welcome invites, new MLS
/// group creator, and active Marmot MLS groups.
#[component]
pub fn MarmotGroupsSidebar(
    selected_group_id: Signal<Option<String>>,
) -> Element {
    let mut show_create = use_signal(|| false);
    let mut new_name = use_signal(String::new);
    let mut new_desc = use_signal(String::new);
    let mut busy = use_signal(|| false);
    let mut status_msg = use_signal(|| None::<String>);

    use_effect(move || {
        if auth_store::AUTH_STATE.read().is_authenticated {
            spawn(async move {
                let _ = marmot_store::ensure_initialized_async().await;
            });
        }
    });

    let groups = marmot_store::MARMOT_GROUPS.read().clone();
    let welcomes = marmot_store::MARMOT_PENDING_WELCOMES.read().clone();
    let kp_ref = marmot_store::MARMOT_KEY_PACKAGE_REF.read().clone();

    rsx! {
        div { class: "p-3 space-y-3 border-b border-border bg-muted/20",
            div { class: "flex items-center justify-between gap-2",
                span { class: "text-xs font-semibold text-foreground",
                    "MLS Encrypted Groups"
                }
                div { class: "flex items-center gap-1.5",
                    button {
                        r#type: "button",
                        class: "px-2 py-1 text-[11px] rounded-md border border-border hover:bg-accent transition disabled:opacity-50",
                        disabled: *busy.read(),
                        onclick: move |_| {
                            spawn(async move {
                                busy.set(true);
                                status_msg.set(None);
                                match marmot_store::sync_welcomes_and_messages().await {
                                    Ok(n) => status_msg.set(Some(format!("Synced ({n} new)"))),
                                    Err(e) => status_msg.set(Some(e)),
                                }
                                busy.set(false);
                            });
                        },
                        "Sync"
                    }
                    button {
                        r#type: "button",
                        class: "px-2 py-1 text-[11px] rounded-md bg-primary text-primary-foreground font-medium hover:opacity-90 transition",
                        onclick: move |_| {
                            let next = !*show_create.read();
                            show_create.set(next);
                        },
                        "+ Group"
                    }
                }
            }

            div { class: "flex items-center justify-between gap-2 text-[11px] bg-background border border-border rounded-md px-2.5 py-1.5",
                span { class: "text-muted-foreground truncate",
                    if let Some(ref kp) = kp_ref {
                        "KeyPackage ready ({&kp[..kp.len().min(8)]}…)"
                    } else {
                        "Publish KeyPackage to receive MLS invites"
                    }
                }
                button {
                    r#type: "button",
                    class: "shrink-0 text-primary font-medium hover:underline disabled:opacity-50",
                    disabled: *busy.read(),
                    onclick: move |_| {
                        spawn(async move {
                            busy.set(true);
                            status_msg.set(None);
                            match marmot_store::publish_key_package().await {
                                Ok(_) => status_msg.set(Some("KeyPackage published (kind 30443)".to_string())),
                                Err(e) => status_msg.set(Some(e)),
                            }
                            busy.set(false);
                        });
                    },
                    if kp_ref.is_some() { "Rotate KP" } else { "Publish KP" }
                }
            }

            if *show_create.read() {
                div { class: "space-y-2 p-2.5 rounded-md border border-border bg-background",
                    input {
                        r#type: "text",
                        placeholder: "Group name",
                        class: "w-full px-2.5 py-1.5 text-xs rounded border border-border bg-background focus:outline-hidden focus:ring-1 focus:ring-primary",
                        value: "{new_name}",
                        oninput: move |e| new_name.set(e.value()),
                    }
                    input {
                        r#type: "text",
                        placeholder: "Description (optional)",
                        class: "w-full px-2.5 py-1.5 text-xs rounded border border-border bg-background focus:outline-hidden focus:ring-1 focus:ring-primary",
                        value: "{new_desc}",
                        oninput: move |e| new_desc.set(e.value()),
                    }
                    div { class: "flex justify-end gap-2",
                        button {
                            r#type: "button",
                            class: "px-2.5 py-1 text-xs text-muted-foreground hover:text-foreground",
                            onclick: move |_| show_create.set(false),
                            "Cancel"
                        }
                        button {
                            r#type: "button",
                            class: "px-2.5 py-1 text-xs rounded bg-primary text-primary-foreground font-medium disabled:opacity-50",
                            disabled: *busy.read() || new_name.read().trim().is_empty(),
                            onclick: move |_| {
                                let name = new_name.read().clone();
                                let desc = new_desc.read().clone();
                                spawn(async move {
                                    busy.set(true);
                                    status_msg.set(None);
                                    match marmot_store::create_group(name, desc).await {
                                        Ok(created) => {
                                            selected_group_id.set(Some(created.mls_group_id_hex));
                                            new_name.set(String::new());
                                            new_desc.set(String::new());
                                            show_create.set(false);
                                            status_msg.set(Some("MLS group created".to_string()));
                                        }
                                        Err(e) => status_msg.set(Some(e)),
                                    }
                                    busy.set(false);
                                });
                            },
                            "Create"
                        }
                    }
                }
            }

            if let Some(msg) = status_msg.read().as_ref() {
                p { class: "text-[11px] text-muted-foreground", "{msg}" }
            }
        }

        if !welcomes.is_empty() {
            div { class: "p-3 border-b border-border bg-primary/5 space-y-2",
                p { class: "text-[11px] font-semibold text-primary",
                    "Pending MLS Invites ({welcomes.len()})"
                }
                for w in welcomes {
                    {
                        let wid = w.wrap_event_id.clone();
                        let sender_short = truncate_pubkey(&w.sender_pubkey_hex);
                        rsx! {
                            div {
                                key: "{wid}",
                                class: "flex items-center justify-between gap-2 text-xs bg-background border border-border rounded-md px-2.5 py-2",
                                div { class: "min-w-0",
                                    p { class: "font-medium truncate", "Invite from {sender_short}" }
                                    p { class: "text-[11px] text-muted-foreground",
                                        "{time::format_relative_time(nostr::types::Timestamp::from(w.created_at))}"
                                    }
                                }
                                div { class: "flex items-center gap-1.5 shrink-0",
                                    button {
                                        r#type: "button",
                                        class: "px-2 py-1 text-[11px] rounded border border-border text-muted-foreground hover:text-foreground transition",
                                        disabled: *busy.read(),
                                        onclick: {
                                            let id = wid.clone();
                                            move |_| marmot_store::dismiss_welcome(&id)
                                        },
                                        "Dismiss"
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-2.5 py-1 text-[11px] rounded bg-primary text-primary-foreground font-medium disabled:opacity-50",
                                        disabled: *busy.read(),
                                        onclick: move |_| {
                                            let id = wid.clone();
                                            spawn(async move {
                                                busy.set(true);
                                                match marmot_store::accept_welcome(&id).await {
                                                    Ok(joined) => {
                                                        selected_group_id.set(Some(joined.mls_group_id_hex));
                                                        status_msg.set(Some(format!("Joined {}", joined.name)));
                                                    }
                                                    Err(e) => status_msg.set(Some(e)),
                                                }
                                                busy.set(false);
                                            });
                                        },
                                        "Accept"
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if groups.is_empty() {
            div { class: "text-center py-10 px-4 text-muted-foreground",
                p { class: "text-sm font-medium text-foreground mb-1", "No MLS groups yet" }
                p { class: "text-xs",
                    "Publish your KeyPackage so peers can invite you, or create a forward-secret MLS group."
                }
            }
        } else {
            div { class: "divide-y divide-border",
                for group in groups {
                    {
                        let gid = group.mls_group_id_hex.clone();
                        let is_selected = selected_group_id.read().as_ref() == Some(&gid);
                        let unread = crate::stores::dms::mls_group_unread_count(&gid);
                        let row_class = if is_selected {
                            "p-3.5 cursor-pointer bg-accent transition"
                        } else {
                            "p-3.5 cursor-pointer hover:bg-accent/50 transition"
                        };
                        rsx! {
                            div {
                                key: "{gid}",
                                class: "{row_class}",
                                onclick: move |_| {
                                    crate::stores::dms::mark_mls_group_read(&gid);
                                    selected_group_id.set(Some(gid.clone()));
                                },
                                div { class: "flex items-center justify-between gap-2",
                                    p { class: "font-semibold text-sm truncate", "{group.name}" }
                                    div { class: "flex items-center gap-1.5 shrink-0",
                                        if unread > 0 {
                                            span { class: "min-w-[20px] h-5 px-1.5 rounded-full bg-blue-500 text-white text-[10px] font-bold flex items-center justify-center",
                                                "{unread}"
                                            }
                                        }
                                        span { class: "text-[10px] px-1.5 py-0.5 rounded bg-muted text-muted-foreground",
                                            "Epoch {group.epoch}"
                                        }
                                    }
                                }
                                if !group.description.is_empty() {
                                    p { class: "text-xs text-muted-foreground truncate mt-0.5", "{group.description}" }
                                }
                                p { class: "text-[11px] text-muted-foreground mt-1",
                                    "{group.members.len()} member(s) · MLS E2EE"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Active Marmot MLS group chat pane with member invitation, PCS key rotation,
/// and encrypted message composer.
#[component]
pub fn MarmotGroupChatView(
    mls_group_id_hex: String,
    #[props(default = None)] on_back: Option<EventHandler<()>>,
) -> Element {
    let mut draft = use_signal(String::new);
    let mut invite_input = use_signal(String::new);
    let mut show_invite = use_signal(|| false);
    let mut sending = use_signal(|| false);
    let uploading_media = use_signal(|| false);
    let media_picker = use_file_picker();
    let mut feedback = use_signal(|| None::<String>);

    let gid_for_read = mls_group_id_hex.clone();
    use_effect(move || {
        crate::stores::dms::mark_mls_group_read(&gid_for_read);
    });

    let group = marmot_store::MARMOT_GROUPS
        .read()
        .iter()
        .find(|g| g.mls_group_id_hex == mls_group_id_hex)
        .cloned();
    let messages = marmot_store::MARMOT_MESSAGES
        .read()
        .get(&mls_group_id_hex)
        .cloned()
        .unwrap_or_default();
    let our_pk = auth_store::AUTH_STATE
        .read()
        .pubkey
        .clone()
        .unwrap_or_default()
        .to_ascii_lowercase();

    let Some(group) = group else {
        return rsx! {
            div { class: "flex-1 flex items-center justify-center text-muted-foreground text-sm",
                "Select an MLS group to start chatting"
            }
        };
    };

    let gid_for_invite = mls_group_id_hex.clone();
    let gid_for_rotate = mls_group_id_hex.clone();
    let gid_for_send = mls_group_id_hex.clone();
    let gid_for_media = mls_group_id_hex.clone();
    let is_disbanded = group.lifecycle == GroupLifecycle::Disbanded;

    rsx! {
        div { class: "flex-1 flex flex-col overflow-hidden",
            div { class: "px-4 py-3 border-b border-border bg-background flex items-center justify-between gap-3",
                div { class: "flex items-center gap-2 min-w-0",
                    if let Some(back) = on_back {
                        button {
                            r#type: "button",
                            aria_label: "Back to conversations",
                            class: "sm:hidden p-1.5 -ml-1 rounded-lg hover:bg-accent text-foreground transition shrink-0",
                            onclick: move |_| back.call(()),
                            "←"
                        }
                    }
                    div { class: "min-w-0",
                        div { class: "flex items-center gap-2",
                            h2 { class: "font-semibold text-base truncate", "{group.name}" }
                            span { class: "text-[11px] px-2 py-0.5 rounded-full bg-primary/10 text-primary font-medium shrink-0",
                                "MLS · Epoch {group.epoch}"
                            }
                        }
                        p { class: "text-xs text-muted-foreground truncate",
                            "{group.members.len()} member(s)"
                            if !group.description.is_empty() {
                                " · {group.description}"
                            }
                        }
                    }
                }
                div { class: "flex items-center gap-2 shrink-0",
                    button {
                        r#type: "button",
                        class: "px-2.5 py-1.5 text-xs rounded-md border border-border hover:bg-accent transition",
                        onclick: move |_| {
                            let next = !*show_invite.read();
                            show_invite.set(next);
                        },
                        "+ Invite"
                    }
                    button {
                        r#type: "button",
                        class: "px-2.5 py-1.5 text-xs rounded-md border border-border hover:bg-accent transition disabled:opacity-50",
                        disabled: *sending.read(),
                        title: "Advance MLS epoch for post-compromise security",
                        onclick: move |_| {
                            let gid = gid_for_rotate.clone();
                            spawn(async move {
                                sending.set(true);
                                feedback.set(None);
                                match marmot_store::rotate_group_keys(&gid).await {
                                    Ok(ep) => feedback.set(Some(format!("Rotated group keys to epoch {ep}"))),
                                    Err(e) => feedback.set(Some(e)),
                                }
                                sending.set(false);
                            });
                        },
                        "Rotate Keys"
                    }
                }
            }

            if *show_invite.read() {
                div { class: "px-4 py-2.5 border-b border-border bg-muted/30 flex items-center gap-2",
                    input {
                        r#type: "text",
                        placeholder: "Peer npub1… or 64-char hex pubkey",
                        class: "flex-1 px-3 py-1.5 text-xs rounded-md border border-border bg-background focus:outline-hidden focus:ring-1 focus:ring-primary",
                        value: "{invite_input}",
                        oninput: move |e| invite_input.set(e.value()),
                    }
                    button {
                        r#type: "button",
                        class: "px-3 py-1.5 text-xs rounded-md bg-primary text-primary-foreground font-medium disabled:opacity-50",
                        disabled: *sending.read() || invite_input.read().trim().is_empty(),
                        onclick: move |_| {
                            let gid = gid_for_invite.clone();
                            let peer = invite_input.read().clone();
                            spawn(async move {
                                sending.set(true);
                                feedback.set(None);
                                match marmot_store::invite_member(&gid, &peer).await {
                                    Ok(pk) => {
                                        invite_input.set(String::new());
                                        show_invite.set(false);
                                        feedback.set(Some(format!(
                                            "Invited {} (Commit + NIP-59 Welcome sent)",
                                            truncate_pubkey(&pk)
                                        )));
                                    }
                                    Err(e) => feedback.set(Some(e)),
                                }
                                sending.set(false);
                            });
                        },
                        "Send Invite"
                    }
                }
            }

            if let Some(msg) = feedback.read().as_ref() {
                div { class: "px-4 py-1.5 text-xs bg-muted/40 border-b border-border text-muted-foreground",
                    "{msg}"
                }
            }

            div { class: "flex-1 overflow-y-auto p-4 space-y-3",
                if messages.is_empty() {
                    div { class: "text-center py-12 text-muted-foreground text-sm",
                        "No messages yet. Messages here are forward-secret MLS encrypted inside ephemeral kind-445 events."
                    }
                } else {
                    for msg in messages {
                        {
                            let is_mine = msg.sender_pubkey_hex.eq_ignore_ascii_case(&our_pk);
                            let sender_label = profiles::get_profile(&msg.sender_pubkey_hex)
                                .and_then(|p| p.display_name.or(p.name))
                                .filter(|s| !s.trim().is_empty())
                                .unwrap_or_else(|| truncate_pubkey(&msg.sender_pubkey_hex));
                            let align = if is_mine { "items-end" } else { "items-start" };
                            let bubble = if is_mine {
                                "bg-primary text-primary-foreground"
                            } else {
                                "bg-muted text-foreground"
                            };
                            let attachments = parse_imeta_tags(&msg.tags);
                            let gid_for_att = mls_group_id_hex.clone();
                            rsx! {
                                div {
                                    key: "{msg.event_id}",
                                    class: "flex flex-col {align}",
                                    div { class: "max-w-[78%] rounded-2xl px-3.5 py-2 {bubble}",
                                        if !is_mine {
                                            p { class: "text-[11px] font-semibold opacity-80 mb-0.5",
                                                "{sender_label}"
                                            }
                                        }
                                        for (att_idx, att) in attachments.into_iter().enumerate() {
                                            MarmotMediaAttachmentView {
                                                key: "{msg.event_id}-att-{att_idx}",
                                                mls_group_id_hex: gid_for_att.clone(),
                                                attachment: att,
                                            }
                                        }
                                        if !msg.content.is_empty() {
                                            p { class: "text-sm whitespace-pre-wrap break-words", "{msg.content}" }
                                        }
                                        p { class: "text-[10px] opacity-70 mt-1 text-end",
                                            "{time::format_relative_time(nostr::types::Timestamp::from(msg.created_at))} · ep {msg.epoch}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            {
                let on_media_picked = {
                    let gid = gid_for_media.clone();
                    move |answer: FilePicked| {
                        let mut uploading_media = uploading_media;
                        let mut feedback = feedback;
                        let mut draft = draft;
                        match answer {
                            Ok(file) => {
                                let gid = gid.clone();
                                let caption = draft.read().clone();
                                uploading_media.set(true);
                                feedback.set(None);
                                spawn(async move {
                                    match marmot_store::send_group_media(
                                        &gid,
                                        file.bytes,
                                        file.name,
                                        file.mime_type,
                                        caption,
                                    )
                                    .await
                                    {
                                        Ok(_) => {
                                            draft.set(String::new());
                                        }
                                        Err(e) => {
                                            feedback.set(Some(e));
                                        }
                                    }
                                    uploading_media.set(false);
                                });
                            }
                            Err(reason) => feedback.set(Some(reason)),
                        }
                    }
                };
                let on_media_picked_btn = on_media_picked.clone();
                rsx! {
                    form {
                        class: "p-3 border-t border-border bg-background flex items-center gap-2",
                        onsubmit: move |e| {
                            e.prevent_default();
                            if is_disbanded {
                                return;
                            }
                            let gid = gid_for_send.clone();
                            let text = draft.read().clone();
                            if text.trim().is_empty() || *sending.read() || *uploading_media.read() {
                                return;
                            }
                            spawn(async move {
                                sending.set(true);
                                feedback.set(None);
                                match marmot_store::send_message(&gid, &text).await {
                                    Ok(_) => draft.set(String::new()),
                                    Err(err) => feedback.set(Some(err)),
                                }
                                sending.set(false);
                            });
                        },
                        input {
                            id: "{media_picker.input_id()}",
                            class: "hidden",
                            r#type: "file",
                            accept: "{MARMOT_ATTACHMENT_SPEC.accept}",
                            onchange: move |_| media_picker.take_input(MARMOT_ATTACHMENT_SPEC, on_media_picked.clone()),
                        }
                        button {
                            r#type: "button",
                            class: "p-2 rounded-full border border-border hover:bg-accent text-muted-foreground hover:text-foreground transition disabled:opacity-50 shrink-0",
                            disabled: is_disbanded || *sending.read() || *uploading_media.read(),
                            title: "Send MLS encrypted attachment (encrypted-media-v2)",
                            aria_label: "Send MLS encrypted attachment",
                            onclick: move |_| media_picker.pick(MARMOT_ATTACHMENT_SPEC, on_media_picked_btn.clone()),
                            if *uploading_media.read() {
                                span { class: "inline-block w-4 h-4 border-2 border-current border-t-transparent rounded-full animate-spin" }
                            } else {
                                crate::components::icons::FileIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                        input {
                            r#type: "text",
                            placeholder: if is_disbanded {
                                "This MLS group has been disbanded"
                            } else if *uploading_media.read() {
                                "Encrypting & uploading attachment…"
                            } else {
                                "Write an MLS-encrypted message…"
                            },
                            disabled: is_disbanded || *uploading_media.read(),
                            class: "flex-1 px-3.5 py-2 text-sm rounded-full border border-border bg-background focus:outline-hidden focus:ring-2 focus:ring-primary disabled:opacity-50",
                            value: "{draft}",
                            oninput: move |e| draft.set(e.value()),
                        }
                        button {
                            r#type: "submit",
                            class: "px-4 py-2 text-sm rounded-full bg-primary text-primary-foreground font-medium disabled:opacity-50",
                            disabled: is_disbanded || *sending.read() || *uploading_media.read() || draft.read().trim().is_empty(),
                            "Send"
                        }
                    }
                }
            }
        }
    }
}

/// Renders an encrypted Marmot `encrypted-media-v2` / `v1` attachment inside an
/// MLS message bubble with ThumbHash preview and on-demand AEAD decryption.
#[component]
fn MarmotMediaAttachmentView(
    mls_group_id_hex: String,
    attachment: MarmotMediaAttachment,
) -> Element {
    let mut decrypted_url = use_signal(|| None::<String>);
    let mut loading = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);

    let placeholder = attachment
        .thumbhash
        .as_deref()
        .and_then(nostrblue_protocol::media_placeholder::thumbhash_to_data_url);

    rsx! {
        div { class: "mb-1.5",
            if let Some(ref data_url) = *decrypted_url.read() {
                if attachment.media_type.starts_with("image/") {
                    img {
                        src: "{data_url}",
                        alt: "{attachment.filename}",
                        class: "max-w-full max-h-72 rounded-lg object-contain",
                    }
                } else if attachment.media_type.starts_with("audio/") {
                    audio { src: "{data_url}", controls: true, class: "max-w-full" }
                } else if attachment.media_type.starts_with("video/") {
                    video { src: "{data_url}", controls: true, class: "max-w-full max-h-72 rounded-lg" }
                } else {
                    a {
                        href: "{data_url}",
                        download: "{attachment.filename}",
                        class: "underline text-xs font-medium",
                        "Download {attachment.filename} ({attachment.media_type})"
                    }
                }
            } else {
                div { class: "flex flex-col gap-1.5",
                    if let Some(ref ph) = placeholder {
                        img {
                            src: "{ph}",
                            alt: "Encrypted attachment preview",
                            class: "w-48 h-32 rounded-lg object-cover blur-xs opacity-85",
                        }
                    }
                    button {
                        r#type: "button",
                        class: "px-3 py-1.5 rounded-lg bg-black/20 hover:bg-black/30 text-xs font-medium transition self-start disabled:opacity-50",
                        disabled: *loading.read(),
                        onclick: {
                            let gid = mls_group_id_hex.clone();
                            let att = attachment.clone();
                            move |_| {
                                let gid = gid.clone();
                                let att = att.clone();
                                loading.set(true);
                                error.set(None);
                                spawn(async move {
                                    match marmot_store::fetch_and_decrypt_group_media(&gid, &att).await {
                                        Ok(url) => decrypted_url.set(Some(url)),
                                        Err(e) => error.set(Some(e)),
                                    }
                                    loading.set(false);
                                });
                            }
                        },
                        if *loading.read() {
                            "Decrypting…"
                        } else {
                            "🔒 Decrypt {attachment.filename} ({attachment.media_type})"
                        }
                    }
                    if let Some(ref err) = *error.read() {
                        p { class: "text-[11px] text-red-200", "{err}" }
                    }
                }
            }
        }
    }
}
