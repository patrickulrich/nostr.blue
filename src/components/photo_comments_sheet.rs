//! Slide-over comments sheet (`Sheet` from `crates/ui`) for public NIP-68
//! photos (live NIP-22 `kind 1111` threads) and private Close Friends photos
//! (E2E-encrypted `kind 1111` rumors).

use nostrblue_protocol::CompactSortExt;
use std::collections::HashSet;

use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr::event::Event;
use nostrblue_protocol::nip68::PhotoPost;
use nostrblue_ui::{Sheet, SheetContent, SheetSide};

use crate::components::icons::{
    CloseIcon, ExternalLinkIcon, LockIcon, MessageCircleIcon, SendIcon, ShieldIcon, SpinnerIcon,
    StarFilledIcon,
};
use crate::components::wot::wot_author_tier;
use crate::components::{NoteFollowReportBanner, RichContent, UserAvatar, WotAuthorCue};
use crate::hooks::{
    apply_global_interaction_delta, use_author_metadata, use_comment_thread, use_mute_block_cache,
};
use crate::routes::Route;
use crate::services::aggregation::InteractionCounts;
use crate::stores::auth_store;
use crate::stores::close_friends_store::delivery::send_private_comment;
use crate::stores::close_friends_store::{
    PrivateComment, CLOSE_FRIENDS_INTERACTIONS, CLOSE_FRIENDS_REVISION,
};
use crate::stores::entity_store::EntityStoreExt;
use crate::stores::nostr_client::{publish_nip22_comment_tracked, HAS_SIGNER};
use crate::stores::social::{
    content_policy,
    wot_store::{self, TrustGroupedSegment},
};
use crate::stores::ui::back_navigation::PHOTO_COMMENTS_SHEET_OPEN;
use crate::utils::{format_relative_time_or, truncate_pubkey};

#[component]
pub fn PhotoCommentsSheet(
    post: Option<PhotoPost>,
    on_close: EventHandler<()>,
) -> Element {
    let is_open = post.is_some();

    use_effect(use_reactive!(|is_open| {
        *PHOTO_COMMENTS_SHEET_OPEN.write() = is_open;
    }));
    use_drop(move || {
        *PHOTO_COMMENTS_SHEET_OPEN.write() = false;
    });

    let Some(active_post) = post else {
        return rsx! {};
    };

    rsx! {
        Sheet {
            open: true,
            on_open_change: move |next: bool| {
                if !next {
                    on_close.call(());
                }
            },
            SheetContent {
                side: SheetSide::Right,
                class: "p-0 flex flex-col bg-background border-l border-border".to_string(),
                style: "gap: 0;",
                aria_label: "Comments",
                if active_post.is_private {
                    PrivateCommentsBody {
                        post: active_post,
                        on_close,
                    }
                } else if let Some(ev) = active_post.event.clone() {
                    PublicCommentsBody {
                        event: ev,
                        title: active_post.title.clone(),
                        on_close,
                    }
                }
            }
        }
    }
}

#[component]
fn PublicCommentsBody(
    event: Event,
    title: Option<String>,
    on_close: EventHandler<()>,
) -> Element {
    let nav = navigator();
    let toast = consume_toast();
    let has_signer = *HAS_SIGNER.read();
    let event_id = event.id;
    let event_id_hex = event.id.to_hex();

    let thread = use_comment_thread(use_memo(use_reactive!(|event_id| Some(event_id))));
    let (muted_posts, blocked_users, muted_words) = use_mute_block_cache();
    let mut draft = use_signal(String::new);
    let mut submitting = use_signal(|| false);
    let mut show_all_expanded = use_signal(|| false);
    let mut revealed_outside = use_signal(HashSet::<String>::new);

    let _wot_ver = *wot_store::WOT_VERSION.read();
    let wot_active = wot_store::is_wot_active();
    let op_pubkey = event.pubkey.to_hex();
    let my_pubkey = auth_store::get_pubkey();

    let mut vouched = HashSet::new();
    vouched.insert(op_pubkey.to_ascii_lowercase());
    if let Some(ref me) = my_pubkey {
        vouched.insert(me.to_ascii_lowercase());
    }

    let muted_posts_snap = muted_posts.read().clone();
    let blocked_users_snap = blocked_users.read().clone();
    let muted_words_snap = muted_words.read().clone();

    let mut comments: Vec<Event> = thread
        .comments
        .read()
        .iter()
        .filter(|c| {
            let cid = c.id.to_hex();
            let cpk = c.pubkey.to_hex();
            if muted_posts_snap.as_ref().is_some_and(|s| s.contains(&cid))
                || blocked_users_snap.as_ref().is_some_and(|s| s.contains(&cpk))
            {
                return false;
            }
            if let Some(words) = muted_words_snap.as_ref() {
                let lower = c.content.to_ascii_lowercase();
                if words.iter().any(|w| !w.is_empty() && lower.contains(w.as_str())) {
                    return false;
                }
            }
            let trusted = vouched.contains(&cpk.to_ascii_lowercase())
                || wot_store::is_known_or_trusted(&cpk);
            content_policy::check_broadcast_spam_readonly(c, trusted).is_clean()
        })
        .cloned()
        .collect();
    if wot_active && comments.len() > 1 {
        comments.sort_compact_by_key(|c| wot_author_tier(&c.pubkey.to_hex(), Some(&op_pubkey), my_pubkey.as_deref()));
    }
    let outside_count = if wot_active {
        comments
            .iter()
            .filter(|c| {
                let pk = c.pubkey.to_hex().to_ascii_lowercase();
                !vouched.contains(&pk)
                    && !wot_store::is_zap_exempt_kind(c.kind)
                    && !wot_store::is_known_or_trusted(&pk)
            })
            .count()
    } else {
        0
    };
    let collapse_enabled = wot_active && !*show_all_expanded.read();
    let revealed_snapshot = revealed_outside.read().clone();
    let comment_segments = wot_store::group_outside_network_runs(
        comments,
        collapse_enabled,
        &revealed_snapshot,
        &vouched,
        |c| c.id.to_hex(),
        |c| c.pubkey.to_hex(),
        |c| c.kind,
        |pk| !wot_store::is_known_or_trusted(pk),
    );
    let has_comments = !comment_segments.is_empty();
    let loading = *thread.loading.read();
    let count = thread.known_total();

    let ev_for_send = event.clone();
    let eid_for_send = event_id_hex.clone();
    let do_submit = Callback::new(move |_: ()| {
        let text = draft.read().trim().to_string();
        if text.is_empty() || *submitting.peek() {
            return;
        }
        submitting.set(true);
        let root_ev = ev_for_send.clone();
        let eid = eid_for_send.clone();
        let add_cb = thread.add;
        spawn(async move {
            match publish_nip22_comment_tracked(&root_ev, text, None).await {
                Ok(result) => {
                    draft.set(String::new());
                    if let Some(published) = result.event {
                        add_cb.call(published);
                    }
                    let delta = InteractionCounts {
                        replies: 1,
                        ..Default::default()
                    };
                    apply_global_interaction_delta(
                        &eid,
                        &delta,
                        nostr::event::Kind::Comment,
                        None,
                        true,
                        None,
                        false,
                        None,
                    );
                }
                Err(e) => {
                    toast.error(format!("Failed to post comment: {e}"), ToastOptions::new());
                }
            }
            submitting.set(false);
        });
    });

    let nav_id = event_id_hex.clone();

    rsx! {
        // Header
        div { class: "flex items-center justify-between gap-2 px-4 py-3 border-b border-border shrink-0",
            div { class: "min-w-0",
                div { class: "flex items-center gap-2",
                    MessageCircleIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                    h2 { class: "text-base font-semibold truncate",
                        if count > 0 { "Comments ({count})" } else { "Comments" }
                    }
                }
                if let Some(t) = title.filter(|s| !s.is_empty()) {
                    p { class: "text-xs text-muted-foreground truncate mt-0.5", "{t}" }
                }
            }
            div { class: "flex items-center gap-1 shrink-0",
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                    onclick: move |_| {
                        on_close.call(());
                        nav.push(Route::PhotoDetail { photo_id: nav_id.clone() });
                    },
                    span { "Full thread" }
                    ExternalLinkIcon { class: "w-3.5 h-3.5".to_string() }
                }
                button {
                    r#type: "button",
                    class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                    aria_label: "Close comments",
                    onclick: move |_| on_close.call(()),
                    CloseIcon { class: "w-4 h-4".to_string() }
                }
            }
        }

        // Scrollable comments list
        div { class: "flex-1 overflow-y-auto scrollbar-styled px-4 py-3 space-y-3",
            if wot_active && outside_count > 0 {
                div { class: "flex items-center justify-between gap-2 pb-1",
                    span { class: "text-[11px] text-muted-foreground",
                        "Web of Trust filter"
                    }
                    div {
                        class: "inline-flex items-center p-0.5 rounded-full bg-muted/70 border border-border/60 text-[11px]",
                        role: "group",
                        aria_label: "Comment trust filter",
                        button {
                            r#type: "button",
                            aria_pressed: "{!*show_all_expanded.read()}",
                            class: if !*show_all_expanded.read() {
                                "inline-flex items-center gap-1 px-2 py-0.5 rounded-full font-semibold bg-background text-emerald-700 dark:text-emerald-300 shadow-2xs transition cursor-pointer"
                            } else {
                                "inline-flex items-center gap-1 px-2 py-0.5 rounded-full font-medium text-muted-foreground hover:text-foreground transition cursor-pointer"
                            },
                            onclick: move |_| show_all_expanded.set(false),
                            ShieldIcon { class: "w-3 h-3".to_string() }
                            span { "Network" }
                        }
                        button {
                            r#type: "button",
                            aria_pressed: "{*show_all_expanded.read()}",
                            class: if *show_all_expanded.read() {
                                "px-2 py-0.5 rounded-full font-semibold bg-background text-foreground shadow-2xs transition cursor-pointer"
                            } else {
                                "px-2 py-0.5 rounded-full font-medium text-muted-foreground hover:text-foreground transition cursor-pointer"
                            },
                            onclick: move |_| show_all_expanded.set(true),
                            "All"
                        }
                    }
                }
            }
            if loading && !has_comments {
                div { class: "flex items-center justify-center py-12 text-muted-foreground gap-2 text-sm",
                    SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                    "Loading comments..."
                }
            } else if !has_comments {
                div { class: "py-12 text-center space-y-1",
                    p { class: "text-sm font-medium text-foreground", "No comments yet" }
                    p { class: "text-xs text-muted-foreground", "Start the conversation on this moment." }
                }
            } else {
                for (seg_idx, segment) in comment_segments.into_iter().enumerate() {
                    match segment {
                        TrustGroupedSegment::Visible(comment) => rsx! {
                            CommentRowItem {
                                key: "{comment.id}",
                                event_id: Some(comment.id.to_hex()),
                                show_wot_cue: true,
                                author_pubkey: comment.pubkey.to_hex(),
                                created_at: comment.created_at.as_secs(),
                                content: comment.content.clone(),
                                tags: comment.tags.as_slice().to_vec(),
                            }
                        },
                        TrustGroupedSegment::CollapsedOutside(hidden) => {
                            let hidden_count = hidden.len();
                            let ids: Vec<String> = hidden.iter().map(|c| c.id.to_hex()).collect();
                            let noun = if hidden_count == 1 { "comment" } else { "comments" };
                            rsx! {
                                div {
                                    key: "photo-cmt-collapsed-{seg_idx}-{hidden_count}",
                                    class: "py-1.5 flex justify-center",
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-muted/60 hover:bg-accent border border-border/70 text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer",
                                        onclick: move |_| {
                                            let mut set = revealed_outside.write();
                                            for id in &ids {
                                                set.insert(id.clone());
                                            }
                                        },
                                        ShieldIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                        span { "Show {hidden_count} {noun} from outside your network" }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // Bottom NIP-22 reply composer
        div { class: "p-3 border-t border-border bg-background shrink-0",
            if has_signer {
                div { class: "flex items-center gap-2",
                    input {
                        r#type: "text",
                        value: "{draft}",
                        placeholder: "Write a comment...",
                        disabled: *submitting.read(),
                        class: "flex-1 px-3.5 py-2 bg-muted/60 border border-border rounded-full text-sm focus:outline-hidden focus:ring-2 focus:ring-ring",
                        oninput: move |e| draft.set(e.value()),
                        onkeydown: move |e| {
                            if e.key() == Key::Enter && !e.modifiers().shift() {
                                e.prevent_default();
                                do_submit.call(());
                            }
                        },
                    }
                    button {
                        r#type: "button",
                        disabled: draft.read().trim().is_empty() || *submitting.read(),
                        class: "p-2.5 rounded-full bg-primary text-primary-foreground hover:opacity-90 disabled:opacity-40 transition shrink-0 cursor-pointer",
                        aria_label: "Send comment",
                        onclick: move |_| do_submit.call(()),
                        if *submitting.read() {
                            SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                        } else {
                            SendIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                }
            } else {
                p { class: "text-xs text-muted-foreground text-center py-1",
                    "Sign in to add a comment."
                }
            }
        }
    }
}

#[component]
fn PrivateCommentsBody(post: PhotoPost, on_close: EventHandler<()>) -> Element {
    let toast = consume_toast();
    let has_signer = *HAS_SIGNER.read();
    let mut draft = use_signal(String::new);
    let mut submitting = use_signal(|| false);

    let _rev = *CLOSE_FRIENDS_REVISION.read();
    let comments: Vec<PrivateComment> = CLOSE_FRIENDS_INTERACTIONS
        .resolve()
        .get_tracked(&post.id)
        .map(|b| b.comments)
        .unwrap_or_default();

    let post_for_send = post.clone();
    let do_submit = Callback::new(move |_: ()| {
        let text = draft.read().trim().to_string();
        if text.is_empty() || *submitting.peek() {
            return;
        }
        submitting.set(true);
        let p = post_for_send.clone();
        spawn(async move {
            match send_private_comment(&p, &text).await {
                Ok(()) => draft.set(String::new()),
                Err(e) => {
                    toast.error(format!("Failed to send private reply: {e}"), ToastOptions::new());
                }
            }
            submitting.set(false);
        });
    });

    rsx! {
        // Header
        div { class: "flex items-center justify-between gap-2 px-4 py-3 border-b border-border shrink-0",
            div { class: "min-w-0",
                div { class: "flex items-center gap-2",
                    span { class: "inline-flex items-center justify-center w-5 h-5 rounded-full bg-emerald-500 text-white",
                        StarFilledIcon { class: "w-3 h-3".to_string() }
                    }
                    h2 { class: "text-base font-semibold truncate",
                        if !comments.is_empty() {
                            "Private Comments ({comments.len()})"
                        } else {
                            "Private Comments"
                        }
                    }
                }
                p { class: "text-[11px] text-emerald-600 dark:text-emerald-400 mt-0.5 inline-flex items-center gap-1",
                    LockIcon { class: "w-3 h-3".to_string() }
                    "End-to-end encrypted Close Friends thread"
                }
            }
            button {
                r#type: "button",
                class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                aria_label: "Close comments",
                onclick: move |_| on_close.call(()),
                CloseIcon { class: "w-4 h-4".to_string() }
            }
        }

        // Scrollable private comments list
        div { class: "flex-1 overflow-y-auto scrollbar-styled px-4 py-3 space-y-3",
            if comments.is_empty() {
                div { class: "py-12 text-center space-y-1",
                    p { class: "text-sm font-medium text-foreground", "No private replies yet" }
                    p { class: "text-xs text-muted-foreground", "Replies here are encrypted and stay inside this Close Friends moment." }
                }
            } else {
                for comment in comments.iter() {
                    CommentRowItem {
                        key: "{comment.id}",
                        author_pubkey: comment.author.clone(),
                        created_at: comment.created_at,
                        content: comment.content.clone(),
                        tags: Vec::new(),
                    }
                }
            }
        }

        // Composer
        div { class: "p-3 border-t border-border bg-background shrink-0",
            if has_signer {
                div { class: "flex items-center gap-2",
                    input {
                        r#type: "text",
                        value: "{draft}",
                        placeholder: "Write an encrypted reply...",
                        disabled: *submitting.read(),
                        class: "flex-1 px-3.5 py-2 bg-muted/60 border border-emerald-500/30 rounded-full text-sm focus:outline-hidden focus:ring-2 focus:ring-emerald-500/50",
                        oninput: move |e| draft.set(e.value()),
                        onkeydown: move |e| {
                            if e.key() == Key::Enter && !e.modifiers().shift() {
                                e.prevent_default();
                                do_submit.call(());
                            }
                        },
                    }
                    button {
                        r#type: "button",
                        disabled: draft.read().trim().is_empty() || *submitting.read(),
                        class: "p-2.5 rounded-full bg-emerald-600 text-white hover:bg-emerald-700 disabled:opacity-40 transition shrink-0 cursor-pointer",
                        aria_label: "Send private comment",
                        onclick: move |_| do_submit.call(()),
                        if *submitting.read() {
                            SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                        } else {
                            SendIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn CommentRowItem(
    #[props(default)] event_id: Option<String>,
    #[props(default = false)] show_wot_cue: bool,
    author_pubkey: String,
    created_at: u64,
    content: String,
    tags: Vec<nostr::event::Tag>,
) -> Element {
    let nav = navigator();
    let meta = use_author_metadata(author_pubkey.clone());
    let name = meta
        .read()
        .as_ref()
        .and_then(|m| m.display_name.clone().or_else(|| m.name.clone()))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| truncate_pubkey(&author_pubkey));
    let picture = meta.read().as_ref().and_then(|m| m.picture.clone());
    let ts = format_relative_time_or(created_at, "just now");
    let pk_nav = author_pubkey.clone();

    rsx! {
        div { class: "flex items-start gap-2.5",
            button {
                r#type: "button",
                class: "shrink-0 cursor-pointer",
                onclick: move |_| {
                    nav.push(Route::Profile { pubkey: pk_nav.clone() });
                },
                UserAvatar {
                    picture,
                    name: name.clone(),
                    class: "w-8 h-8 rounded-full".to_string(),
                    author_pubkey: Some(author_pubkey.clone()),
                }
            }
            div { class: "flex-1 min-w-0 bg-muted/40 rounded-2xl px-3 py-2",
                div { class: "flex items-baseline justify-between gap-2",
                    div { class: "flex items-center gap-1 min-w-0",
                        span { class: "text-xs font-semibold text-foreground truncate", "{name}" }
                        if show_wot_cue {
                            WotAuthorCue { author_pubkey: author_pubkey.clone() }
                        }
                    }
                    span { class: "text-[11px] text-muted-foreground shrink-0", "{ts}" }
                }
                if let Some(ref eid) = event_id {
                    div { class: "mt-1 empty:hidden",
                        NoteFollowReportBanner { event_id: eid.clone() }
                    }
                }
                div { class: "text-sm text-foreground/95 mt-0.5 break-words",
                    RichContent {
                        content,
                        tags,
                        interactive_media: false,
                    }
                }
            }
        }
    }
}
