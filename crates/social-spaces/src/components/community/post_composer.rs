//! Community Post & Reply Composer Components (NIP-72 / NIP-22)
//!
//! Built on `use_composer_editor`, `ComposerBody`, `ComposerMediaTray`, and
//! `NostrPublishOptionsBar`, with optional post titles, Blossom media + NIP-92
//! `imeta` tags, NIP-36 content warnings, zap splits, and live NIP-9B rule
//! validation warnings.

use crate::components::composer::{
    ComposerMediaItem, ComposerMediaTray, NostrOptionsCaps, NostrOptionsState,
    NostrPublishOptionsBar,
};
use crate::components::icons::{AlertTriangleIcon, CameraIcon, CloseIcon, SettingsIcon};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::{ComposerBody, ConfirmModal, Modal};
use crate::hooks::{
    calculate_multi_hash, use_composer_editor, use_unsaved_changes, ComposerConfig,
};
use crate::stores::auth_store;
use crate::stores::community_store::{
    post_to_community_with_tags, reply_to_post_with_tags, validate_draft_against_rules,
    Community, CommunityPost, COMMUNITY_RULES_CACHE, KIND_COMMUNITY_POST,
};
use crate::stores::entity_store::EntityStoreExt;
use crate::stores::nostr_client::HAS_SIGNER;
use crate::utils::format::format_npub_short;
use dioxus::prelude::*;
use nostr_sdk::prelude::{PublicKey, Tag};

fn assemble_content_and_tags(
    raw_content: &str,
    title: &str,
    media_items: &[ComposerMediaItem],
    options: &NostrOptionsState,
    is_sensitive_editor: bool,
    sensitive_reason_editor: &str,
    is_protected_editor: bool,
) -> (String, Vec<Tag>) {
    let mut body = raw_content.trim().to_string();
    let mut extra_tags: Vec<Tag> = Vec::new();

    if !title.trim().is_empty() {
        extra_tags.push(Tag::custom("title", vec![title.trim().to_string()]));
    }

    // Append media tray URLs that aren't already pasted in body
    for item in media_items {
        let u = item.url.trim();
        if !u.is_empty() && !body.contains(u) {
            if !body.is_empty() {
                body.push('\n');
            }
            body.push_str(u);
        }
    }

    // Consume NIP-92 imeta tags from inline Blossom uploads
    let mut emitted_imeta_urls = std::collections::HashSet::new();
    for raw_tag in crate::stores::media::imeta::take_imeta_tags_for(&body) {
        for field in &raw_tag {
            if let Some(u) = field.strip_prefix("url ") {
                emitted_imeta_urls.insert(u.to_string());
            }
        }
        if raw_tag.len() >= 2 {
            extra_tags.push(Tag::custom("imeta", raw_tag[1..].to_vec()));
        }
    }

    // Emit imeta tags for media-tray items (carrying NIP-92 alt text)
    for item in media_items {
        let u = item.url.trim();
        if u.is_empty() || emitted_imeta_urls.contains(u) {
            continue;
        }
        let mut fields = vec![format!("url {u}")];
        if !item.alt.trim().is_empty() {
            fields.push(format!("alt {}", item.alt.trim()));
        }
        extra_tags.push(Tag::custom("imeta", fields));
    }

    // Publish options (content warning, protected, zap splits, zapraiser)
    let mut merged_opts = options.clone();
    if is_sensitive_editor && !merged_opts.is_sensitive {
        merged_opts.is_sensitive = true;
        if merged_opts.sensitive_reason.is_empty() {
            merged_opts.sensitive_reason = sensitive_reason_editor.to_string();
        }
    }
    if is_protected_editor {
        merged_opts.is_protected = true;
    }
    extra_tags.extend(merged_opts.to_publish_options().to_nostr_tags());

    (body, extra_tags)
}

/// Modal composer for creating top-level posts or replies inside a NIP-72 community.
#[component]
pub fn CommunityPostComposer(
    community: Community,
    #[props(default)] reply_to: Option<CommunityPost>,
    on_close: EventHandler<()>,
    #[props(default)] on_success: Option<EventHandler<String>>,
) -> Element {
    let open = use_signal(|| true);
    let is_reply = reply_to.is_some();
    let draft_ctx = format!(
        "community:{}:{}",
        community.a_tag,
        reply_to
            .as_ref()
            .map(|r| r.id.as_str())
            .unwrap_or("new")
    );
    let mut editor = use_composer_editor(ComposerConfig {
        draft_context: Some(draft_ctx),
        initial_content: String::new(),
        initial_mentions: Vec::new(),
    });
    let mut title = use_signal(String::new);
    let mut media_items = use_signal(Vec::<ComposerMediaItem>::new);
    let mut show_media_tray = use_signal(|| false);
    let mut show_options = use_signal(|| false);
    let nostr_options = use_signal(NostrOptionsState::default);
    let mut error = use_signal(|| Option::<String>::None);
    let mut show_discard_confirm = use_signal(|| false);

    let content_hash = use_memo(move || {
        let body = editor.content.read();
        let t = title.read();
        let m_len = media_items.read().len().to_string();
        calculate_multi_hash(&[&body, &t, &m_len])
    });
    let unsaved = use_unsaved_changes(content_hash);
    let has_signer = *HAS_SIGNER.read();
    let current_pk = auth_store::get_pubkey().unwrap_or_default();

    // Optional NIP-9B structured rule validation warnings
    let rule_warnings: Vec<String> = COMMUNITY_RULES_CACHE
        .resolve()
        .get_tracked(&community.a_tag)
        .map(|rules| {
            let body_bytes = editor.content.read().len();
            validate_draft_against_rules(&rules, &current_pk, KIND_COMMUNITY_POST, body_bytes)
        })
        .unwrap_or_default();

    let thread_participants: Vec<PublicKey> = reply_to
        .as_ref()
        .and_then(|r| PublicKey::from_hex(&r.pubkey).ok())
        .into_iter()
        .collect();

    let community_for_post = community.clone();
    let reply_to_for_post = reply_to.clone();
    let handle_submit = move |_: ()| {
        if *editor.is_publishing.peek() {
            return;
        }
        let wire_content = editor.materialized_content();
        let title_val = title.read().clone();
        let items_snap = media_items.read().clone();
        let opts_snap = nostr_options.read().clone();
        let is_sens = *editor.is_sensitive.read();
        let sens_reason = editor.sensitive_reason.read().clone();
        let is_prot = *editor.is_protected.read();

        let (final_content, extra_tags) = assemble_content_and_tags(
            &wire_content,
            if is_reply { "" } else { &title_val },
            &items_snap,
            &opts_snap,
            is_sens,
            &sens_reason,
            is_prot,
        );
        if final_content.trim().is_empty() {
            error.set(Some("Post content cannot be empty.".to_string()));
            return;
        }

        let comm = community_for_post.clone();
        let parent = reply_to_for_post.clone();
        editor.is_publishing.set(true);
        error.set(None);

        spawn(async move {
            let res = if let Some(ref parent_post) = parent {
                reply_to_post_with_tags(&comm, parent_post, &final_content, extra_tags).await
            } else {
                post_to_community_with_tags(&comm, &final_content, extra_tags).await
            };
            match res {
                Ok(event_id) => {
                    unsaved.mark_saved(*content_hash.read());
                    editor.clear();
                    editor.clear_draft();
                    title.set(String::new());
                    media_items.set(Vec::new());
                    editor.is_publishing.set(false);
                    if let Some(ref cb) = on_success {
                        cb.call(event_id);
                    }
                    on_close.call(());
                }
                Err(e) => {
                    error.set(Some(e));
                    editor.is_publishing.set(false);
                }
            }
        });
    };

    let request_close = use_callback(move |_: ()| {
        if *unsaved.is_dirty.peek() {
            show_discard_confirm.set(true);
        } else {
            on_close.call(());
        }
    });

    let comm_name = community.display_name().to_string();

    rsx! {
        Modal {
            open,
            on_close: move |_| request_close.call(()),
            size: ModalSize::Lg,
            div { class: "flex flex-col max-h-[88dvh]",
                // Modal Header
                div { class: "flex items-center justify-between px-5 py-3.5 border-b border-border shrink-0",
                    div { class: "min-w-0",
                        DialogTitle { class: "text-base font-bold truncate",
                            if is_reply { "Reply in {comm_name}" } else { "New Post in {comm_name}" }
                        }
                        p { class: "text-xs text-muted-foreground font-mono truncate",
                            "n/{community.d_tag}"
                        }
                    }
                    button {
                        r#type: "button",
                        aria_label: "Close composer",
                        class: "p-1.5 rounded-lg hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                        onclick: move |_| request_close.call(()),
                        CloseIcon { class: "w-4 h-4".to_string() }
                    }
                }

                // Scrollable body (.scrollbar-styled per design system §3)
                div { class: "flex-1 min-h-0 overflow-y-auto scrollbar-styled px-5 py-4 space-y-4",
                    if let Some(ref parent) = reply_to {
                        div { class: "p-3 rounded-xl bg-muted/50 border border-border/70 text-xs space-y-1",
                            div { class: "font-medium text-muted-foreground",
                                "Replying to {format_npub_short(&parent.pubkey)}"
                            }
                            p { class: "line-clamp-3 text-foreground/90 whitespace-pre-wrap",
                                "{parent.content}"
                            }
                        }
                    }

                    if !rule_warnings.is_empty() {
                        div { class: "p-3 rounded-xl bg-amber-500/12 border border-amber-500/30 text-xs text-amber-800 dark:text-amber-200 space-y-1",
                            div { class: "font-semibold flex items-center gap-1.5",
                                AlertTriangleIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                "Community Rule Notice (NIP-9B)"
                            }
                            for w in rule_warnings.iter() {
                                p { "{w}" }
                            }
                        }
                    }

                    if let Some(ref err) = *error.read() {
                        div { class: "p-3 rounded-xl bg-destructive/10 border border-destructive/30 text-sm text-destructive",
                            "{err}"
                        }
                    }

                    if !has_signer {
                        div { class: "p-4 rounded-xl bg-muted/50 border border-border text-sm text-muted-foreground text-center",
                            "Sign in with a Nostr signer to post in this community."
                        }
                    } else {
                        if !is_reply {
                            input {
                                r#type: "text",
                                class: "w-full px-3.5 py-2.5 rounded-xl border border-border bg-background text-sm font-semibold focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                placeholder: "Post title (optional)",
                                value: "{title}",
                                disabled: *editor.is_publishing.read(),
                                oninput: move |e| title.set(e.value()),
                            }
                        }

                        ComposerBody {
                            editor,
                            placeholder: if is_reply {
                                "Write your reply…".to_string()
                            } else {
                                "Share a discussion, question, or link with the community…".to_string()
                            },
                            textarea_rows: 5,
                            publish_label: if is_reply { "Reply".to_string() } else { "Post".to_string() },
                            on_publish: handle_submit,
                            on_cancel: move |_| request_close.call(()),
                            thread_participants: (!thread_participants.is_empty()).then_some(thread_participants),
                        }

                        div { class: "flex items-center gap-2 flex-wrap pt-1",
                            button {
                                r#type: "button",
                                class: if *show_media_tray.read() || !media_items.read().is_empty() {
                                    "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg bg-primary/12 text-primary text-xs font-medium cursor-pointer"
                                } else {
                                    "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg border border-border text-muted-foreground hover:text-foreground hover:bg-accent text-xs font-medium cursor-pointer"
                                },
                                onclick: move |_| {
                                    let cur = *show_media_tray.peek();
                                    show_media_tray.set(!cur);
                                },
                                CameraIcon { class: "w-3.5 h-3.5".to_string() }
                                if media_items.read().is_empty() {
                                    "Attach Media"
                                } else {
                                    "Media ({media_items.read().len()})"
                                }
                            }
                            button {
                                r#type: "button",
                                class: if *show_options.read() {
                                    "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg bg-primary/12 text-primary text-xs font-medium cursor-pointer"
                                } else {
                                    "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg border border-border text-muted-foreground hover:text-foreground hover:bg-accent text-xs font-medium cursor-pointer"
                                },
                                onclick: move |_| {
                                    let cur = *show_options.peek();
                                    show_options.set(!cur);
                                },
                                SettingsIcon { class: "w-3.5 h-3.5".to_string() }
                                "Publish Options"
                            }
                        }

                        if *show_media_tray.read() {
                            ComposerMediaTray {
                                items: media_items,
                                accept: "image/*,video/*",
                                button_label: "Upload Image/Video to Blossom".to_string(),
                                disabled: *editor.is_publishing.read(),
                            }
                        }

                        if *show_options.read() {
                            NostrPublishOptionsBar {
                                state: nostr_options,
                                caps: NostrOptionsCaps::MEDIA,
                                event_kind: KIND_COMMUNITY_POST,
                            }
                        }
                    }
                }
            }
        }

        if *show_discard_confirm.read() {
            ConfirmModal {
                title: "Discard draft?".to_string(),
                message: "You have unsaved changes. Discard them and close?".to_string(),
                confirm_text: Some("Discard".to_string()),
                cancel_text: Some("Keep editing".to_string()),
                on_confirm: move |_| {
                    show_discard_confirm.set(false);
                    unsaved.mark_saved(*content_hash.read());
                    editor.clear();
                    editor.clear_draft();
                    on_close.call(());
                },
                on_cancel: move |_| show_discard_confirm.set(false),
            }
        }
    }
}

/// Compact inline composer card embedded inside `CommunityViewer` & `CommunityPostDetail`.
#[component]
pub fn CommunityPostComposerInline(
    community: Community,
    #[props(default)] reply_to: Option<CommunityPost>,
    #[props(default)] on_success: Option<EventHandler<String>>,
) -> Element {
    let has_signer = *HAS_SIGNER.read();
    let is_reply = reply_to.is_some();
    let mut expanded = use_signal(move || is_reply);
    let mut title = use_signal(String::new);
    let mut media_items = use_signal(Vec::<ComposerMediaItem>::new);
    let mut show_media_tray = use_signal(|| false);
    let mut show_options = use_signal(|| false);
    let nostr_options = use_signal(NostrOptionsState::default);
    let mut error = use_signal(|| Option::<String>::None);

    let draft_ctx = format!(
        "community-inline:{}:{}",
        community.a_tag,
        reply_to
            .as_ref()
            .map(|r| r.id.as_str())
            .unwrap_or("root")
    );
    let mut editor = use_composer_editor(ComposerConfig {
        draft_context: Some(draft_ctx),
        initial_content: String::new(),
        initial_mentions: Vec::new(),
    });
    let collapse_composer = use_callback(move |()| expanded.set(false));

    if !has_signer {
        return rsx! {};
    }

    let current_pk = auth_store::get_pubkey().unwrap_or_default();
    let rule_warnings: Vec<String> = COMMUNITY_RULES_CACHE
        .resolve()
        .get_tracked(&community.a_tag)
        .map(|rules| {
            validate_draft_against_rules(
                &rules,
                &current_pk,
                KIND_COMMUNITY_POST,
                editor.content.read().len(),
            )
        })
        .unwrap_or_default();

    let community_for_post = community.clone();
    let reply_to_for_post = reply_to.clone();
    let handle_submit = move |_: ()| {
        if *editor.is_publishing.peek() {
            return;
        }
        let wire_content = editor.materialized_content();
        let title_val = title.read().clone();
        let items_snap = media_items.read().clone();
        let opts_snap = nostr_options.read().clone();
        let is_sens = *editor.is_sensitive.read();
        let sens_reason = editor.sensitive_reason.read().clone();
        let is_prot = *editor.is_protected.read();

        let (final_content, extra_tags) = assemble_content_and_tags(
            &wire_content,
            if is_reply { "" } else { &title_val },
            &items_snap,
            &opts_snap,
            is_sens,
            &sens_reason,
            is_prot,
        );
        if final_content.trim().is_empty() {
            error.set(Some("Post content cannot be empty.".to_string()));
            return;
        }

        let comm = community_for_post.clone();
        let parent = reply_to_for_post.clone();
        editor.is_publishing.set(true);
        error.set(None);

        spawn(async move {
            let res = if let Some(ref parent_post) = parent {
                reply_to_post_with_tags(&comm, parent_post, &final_content, extra_tags).await
            } else {
                post_to_community_with_tags(&comm, &final_content, extra_tags).await
            };
            match res {
                Ok(event_id) => {
                    editor.clear();
                    editor.clear_draft();
                    title.set(String::new());
                    media_items.set(Vec::new());
                    show_media_tray.set(false);
                    show_options.set(false);
                    if !is_reply {
                        expanded.set(false);
                    }
                    editor.is_publishing.set(false);
                    if let Some(ref cb) = on_success {
                        cb.call(event_id);
                    }
                }
                Err(e) => {
                    error.set(Some(e));
                    editor.is_publishing.set(false);
                }
            }
        });
    };

    if !*expanded.read() && !is_reply {
        return rsx! {
            button {
                r#type: "button",
                class: "w-full flex items-center gap-3 px-4 py-3 rounded-2xl border border-border bg-card hover:border-primary/40 text-left text-sm text-muted-foreground transition cursor-pointer",
                onclick: move |_| expanded.set(true),
                span { class: "flex-1", "Start a discussion in {community.display_name()}…" }
                span { class: "px-3 py-1 rounded-full bg-primary text-primary-foreground text-xs font-semibold shrink-0",
                    "New Post"
                }
            }
        };
    }

    rsx! {
        div { class: "rounded-2xl border border-border bg-card p-4 space-y-3",
            if !rule_warnings.is_empty() {
                div { class: "p-2.5 rounded-xl bg-amber-500/12 border border-amber-500/30 text-xs text-amber-800 dark:text-amber-200 space-y-0.5",
                    for w in rule_warnings.iter() {
                        p { "{w}" }
                    }
                }
            }

            if let Some(ref err) = *error.read() {
                div { class: "p-2.5 rounded-xl bg-destructive/10 border border-destructive/25 text-xs text-destructive",
                    "{err}"
                }
            }

            if !is_reply {
                input {
                    r#type: "text",
                    class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm font-semibold focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                    placeholder: "Title (optional)",
                    value: "{title}",
                    disabled: *editor.is_publishing.read(),
                    oninput: move |e| title.set(e.value()),
                }
            }

            ComposerBody {
                editor,
                placeholder: if is_reply {
                    "Add a reply…".to_string()
                } else {
                    "Write your post…".to_string()
                },
                textarea_rows: if is_reply { 3 } else { 4 },
                publish_label: if is_reply { "Reply".to_string() } else { "Post".to_string() },
                on_publish: handle_submit,
                on_cancel: (!is_reply).then_some(collapse_composer),
            }

            div { class: "flex items-center gap-2 flex-wrap",
                button {
                    r#type: "button",
                    class: if *show_media_tray.read() || !media_items.read().is_empty() {
                        "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-lg bg-primary/12 text-primary text-xs font-medium cursor-pointer"
                    } else {
                        "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-lg border border-border text-muted-foreground hover:text-foreground hover:bg-accent text-xs font-medium cursor-pointer"
                    },
                    onclick: move |_| {
                        let cur = *show_media_tray.peek();
                        show_media_tray.set(!cur);
                    },
                    CameraIcon { class: "w-3.5 h-3.5".to_string() }
                    if media_items.read().is_empty() {
                        "Media"
                    } else {
                        "Media ({media_items.read().len()})"
                    }
                }
                button {
                    r#type: "button",
                    class: if *show_options.read() {
                        "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-lg bg-primary/12 text-primary text-xs font-medium cursor-pointer"
                    } else {
                        "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-lg border border-border text-muted-foreground hover:text-foreground hover:bg-accent text-xs font-medium cursor-pointer"
                    },
                    onclick: move |_| {
                        let cur = *show_options.peek();
                        show_options.set(!cur);
                    },
                    SettingsIcon { class: "w-3.5 h-3.5".to_string() }
                    "Options"
                }
            }

            if *show_media_tray.read() {
                ComposerMediaTray {
                    items: media_items,
                    accept: "image/*,video/*",
                    button_label: "Upload Image/Video to Blossom".to_string(),
                    disabled: *editor.is_publishing.read(),
                }
            }

            if *show_options.read() {
                NostrPublishOptionsBar {
                    state: nostr_options,
                    caps: NostrOptionsCaps::MEDIA,
                    event_kind: KIND_COMMUNITY_POST,
                }
            }
        }
    }
}
