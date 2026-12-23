//! Community Post Card Component (NIP-72)
//!
//! Renders a community post or threaded reply with:
//! - Semantic design tokens & `crates/icons` SVG primitives (zero raw inline `<svg>`)
//! - `data-event-id` viewport engagement binding + O(1) reactive `get_global_interaction`
//! - `WotAuthorCue`, `NoteFollowReportBanner`, `ApprovalBadge`, Pinned indicator
//! - `ZapModal` (attaching community `a`-tag + community relays)
//! - `ReportModal` (attaching community `a`-tag + BUD-09 blob hashes)
//! - 3-dot `ActionMenuTrigger`/`ActionMenuPanel` (Approve, Remove, Pin/Unpin `34554`,
//!   Ban Author `34553`, Open Thread, Copy Link, Report)

use crate::components::icons::{
    CheckIcon, ClockIcon, CommentIcon, CopyIcon, CrownIcon, ExternalLinkIcon, FlagIcon, HeartIcon,
    PinIcon, ShieldIcon, StarIcon, TrashOutlineIcon, XCircleIcon, ZapIcon,
};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::note_card::NoteFollowReportBanner;
use crate::components::wot::WotAuthorCue;
use crate::components::{
    AuthorHeader, CommunityPostComposer, ConfirmModal, Modal, ReportModal, RichContent,
    SensitiveGuard, ZapModal,
};
use crate::hooks::{get_global_interaction, use_reaction, ReactionState};
use crate::routes::Route;
use crate::services::aggregation::InteractionCounts;
use crate::stores::auth_store;
use crate::stores::community_store::{
    approve_post, ban_member, can_moderate, pin_post, remove_post, unpin_post, ApprovalStatus,
    AutoApprovalReason, Community, CommunityPost, UserRole,
};
use crate::stores::media::blossom_uri::extract_blob_hashes;
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::profiles::get_cached_profile_tracked;
use crate::stores::ui::notices::{push_notice, NoticeLevel, UserNotice};
use crate::stores::ui::settings_store::get_canonical_external_origin;
use crate::utils::format::{format_npub_short, format_relative_time_or, format_sats_human};
use crate::utils::nip36;
use dioxus::prelude::*;
use nostr_sdk::prelude::Tag;
use nostrblue_ui::{ActionMenuPanel, ActionMenuTrigger, MENU_ITEM_CLASS};

const MAX_VISUAL_DEPTH: usize = 4;

/// Post card for community feeds and dedicated thread detail pages.
#[component]
pub fn CommunityPostCard(
    post: CommunityPost,
    community: Community,
    #[props(default = 0)] depth: usize,
    #[props(default)] interaction_counts: Option<InteractionCounts>,
    #[props(default = true)] show_actions: bool,
    #[props(default = false)] show_moderation: bool,
    #[props(default = false)] is_pinned: bool,
    #[props(default = true)] clickable: bool,
    #[props(default)] on_reply_success: Option<EventHandler<String>>,
    #[props(default)] on_moderation_complete: Option<EventHandler<()>>,
) -> Element {
    let nav = navigator();
    let visibility =
        crate::stores::social::content_policy::use_event_visibility(post.event.clone());
    let mut approving = use_signal(|| false);
    let mut removing = use_signal(|| false);
    let mut pinning = use_signal(|| false);
    let mut show_menu = use_signal(|| false);
    let mut show_remove_dialog = use_signal(|| false);
    let mut show_ban_confirm = use_signal(|| false);
    let mut show_reply_composer = use_signal(|| false);
    let mut show_report_modal = use_signal(|| false);
    let mut show_zap_modal = use_signal(|| false);
    let mut remove_reason = use_signal(String::new);
    let mut error = use_signal(|| Option::<String>::None);

    let has_signer = *HAS_SIGNER.read();
    let current_pubkey = auth_store::get_pubkey();
    let is_moderator = current_pubkey
        .as_deref()
        .is_some_and(|pk| can_moderate(pk, &community));
    let author_is_mod = can_moderate(&post.pubkey, &community);

    let profile = get_cached_profile_tracked(&post.pubkey);
    let author_name = profile
        .as_ref()
        .and_then(|p| p.resolved_name())
        .unwrap_or_else(|| format_npub_short(&post.pubkey));
    let author_picture = profile.as_ref().and_then(|p| p.picture.clone());
    let time_ago = format_relative_time_or(post.created_at, "just now");

    // Merge viewport-loaded O(1) registry counts with any passed counts
    let effective_counts = get_global_interaction(&post.id).or(interaction_counts);
    let reaction = use_reaction(
        post.id.clone(),
        post.pubkey.clone(),
        effective_counts.as_ref(),
    );
    let reply_count = effective_counts.as_ref().map(|c| c.replies).unwrap_or(0);
    let zap_amount = effective_counts
        .as_ref()
        .map(|c| c.zap_amount_sats)
        .unwrap_or(0);

    let indent_class = match depth.min(MAX_VISUAL_DEPTH) {
        0 => "",
        1 => "ml-3 sm:ml-5 border-l-2 border-primary/30 pl-3",
        2 => "ml-5 sm:ml-9 border-l-2 border-violet-500/30 pl-3",
        3 => "ml-7 sm:ml-12 border-l-2 border-emerald-500/30 pl-3",
        _ => "ml-8 sm:ml-14 border-l-2 border-amber-500/30 pl-3",
    };

    let post_for_approve = post.clone();
    let comm_for_approve = community.clone();
    let handle_approve = use_callback(move |_: ()| {
        if *approving.peek() {
            return;
        }
        let p = post_for_approve.clone();
        let c = comm_for_approve.clone();
        approving.set(true);
        error.set(None);
        spawn(async move {
            match approve_post(&c, &p).await {
                Ok(_) => {
                    push_notice(UserNotice::General {
                        level: NoticeLevel::Success,
                        title: "Post approved".to_string(),
                        body: "Published NIP-72 kind 4550 approval.".to_string(),
                    });
                    if let Some(ref cb) = on_moderation_complete {
                        cb.call(());
                    }
                }
                Err(e) => error.set(Some(e)),
            }
            approving.set(false);
        });
    });

    let post_for_remove = post.clone();
    let comm_for_remove = community.clone();
    let handle_remove = move |_| {
        if *removing.peek() {
            return;
        }
        let p = post_for_remove.clone();
        let c = comm_for_remove.clone();
        let reason = remove_reason.read().trim().to_string();
        removing.set(true);
        error.set(None);
        spawn(async move {
            let reason_opt = (!reason.is_empty()).then_some(reason.as_str());
            match remove_post(&c, &p, reason_opt).await {
                Ok(_) => {
                    show_remove_dialog.set(false);
                    remove_reason.set(String::new());
                    push_notice(UserNotice::General {
                        level: NoticeLevel::Info,
                        title: "Post removed".to_string(),
                        body: "Published NIP-72 kind 4551 removal.".to_string(),
                    });
                    if let Some(ref cb) = on_moderation_complete {
                        cb.call(());
                    }
                }
                Err(e) => error.set(Some(e)),
            }
            removing.set(false);
        });
    };

    let comm_for_pin = community.clone();
    let post_id_for_pin = post.id.clone();
    let handle_toggle_pin = move |_| {
        if *pinning.peek() {
            return;
        }
        let c = comm_for_pin.clone();
        let pid = post_id_for_pin.clone();
        let currently_pinned = is_pinned;
        pinning.set(true);
        show_menu.set(false);
        spawn(async move {
            let res = if currently_pinned {
                unpin_post(&c, &pid).await
            } else {
                pin_post(&c, &pid).await
            };
            match res {
                Ok(_) => {
                    push_notice(UserNotice::General {
                        level: NoticeLevel::Success,
                        title: if currently_pinned {
                            "Post unpinned".to_string()
                        } else {
                            "Post pinned".to_string()
                        },
                        body: "Updated community pinned posts (kind 34554).".to_string(),
                    });
                    if let Some(ref cb) = on_moderation_complete {
                        cb.call(());
                    }
                }
                Err(e) => error.set(Some(e)),
            }
            pinning.set(false);
        });
    };

    let comm_for_ban = community.clone();
    let author_for_ban = post.pubkey.clone();
    let handle_confirm_ban = move |_| {
        let c = comm_for_ban.clone();
        let pk = author_for_ban.clone();
        show_ban_confirm.set(false);
        spawn(async move {
            match ban_member(&c, &pk, None).await {
                Ok(_) => {
                    push_notice(UserNotice::General {
                        level: NoticeLevel::Warning,
                        title: "Author banned".to_string(),
                        body: "Added user to community ban list (kind 34553).".to_string(),
                    });
                    if let Some(ref cb) = on_moderation_complete {
                        cb.call(());
                    }
                }
                Err(e) => error.set(Some(e)),
            }
        });
    };

    if crate::stores::social::content_policy::is_hidden(&visibility.read()) {
        return rsx! {};
    }

    let naddr_for_nav = community.naddr.clone();
    let post_id_for_nav = post.id.clone();
    let naddr_for_copy = community.naddr.clone();
    let post_id_for_copy = post.id.clone();
    let naddr_for_menu = community.naddr.clone();
    let post_id_for_menu = post.id.clone();

    let content_warning = nip36::get_content_warning(&post.event.tags);

    rsx! {
        article {
            "data-event-id": "{post.id}",
            class: if clickable {
                "p-4 rounded-2xl border border-border/80 bg-card hover:border-primary/35 transition cursor-pointer {indent_class}"
            } else {
                "p-4 rounded-2xl border border-border/80 bg-card {indent_class}"
            },
            onclick: move |_| {
                if clickable {
                    nav.push(Route::CommunityPostDetail {
                        naddr: naddr_for_nav.clone(),
                        event_id: post_id_for_nav.clone(),
                    });
                }
            },

            if let Some(ref err) = *error.read() {
                div { class: "mb-3 p-2.5 rounded-xl bg-destructive/10 border border-destructive/25 text-xs text-destructive",
                    "{err}"
                }
            }

            if is_pinned {
                div { class: "mb-2 inline-flex items-center gap-1 text-[11px] font-semibold text-primary",
                    PinIcon { class: "w-3 h-3".to_string(), filled: true }
                    "Pinned by moderators"
                }
            }

            if depth > MAX_VISUAL_DEPTH {
                div { class: "text-[11px] text-muted-foreground mb-1.5",
                    "Nested {depth} levels deep"
                }
            }

            // Header row: author + role/approval + WoT + 3-dot menu
            div { class: "flex items-start justify-between gap-2 mb-2.5",
                div {
                    class: "min-w-0 flex-1",
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    AuthorHeader {
                        pubkey: post.pubkey.clone(),
                        name: author_name.clone(),
                        picture: author_picture.clone(),
                        avatar_class: "w-9 h-9 rounded-full".to_string(),
                        alt: "Author avatar".to_string(),
                        name_class: "text-sm font-semibold hover:underline".to_string(),
                        subtitle: rsx! {
                            div { class: "flex items-center gap-1.5 text-xs text-muted-foreground flex-wrap",
                                span { "{time_ago}" }
                                WotAuthorCue { author_pubkey: post.pubkey.clone() }
                            }
                        },
                        ApprovalBadge { status: post.approval_status.clone() }
                    }
                }

                // 3-dot action menu
                div {
                    class: "relative shrink-0",
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    ActionMenuTrigger {
                        label: "Post options".to_string(),
                        is_open: show_menu,
                        class: Some("p-1.5 rounded-lg hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer".to_string()),
                        icon_class: "w-4 h-4".to_string(),
                    }
                    if *show_menu.read() {
                        ActionMenuPanel {
                            label: "Post options".to_string(),
                            is_open: show_menu,
                            class: Some("w-48".to_string()),
                            if clickable {
                                button {
                                    r#type: "button",
                                    class: MENU_ITEM_CLASS,
                                    onclick: move |_| {
                                        show_menu.set(false);
                                        nav.push(Route::CommunityPostDetail {
                                            naddr: naddr_for_menu.clone(),
                                            event_id: post_id_for_menu.clone(),
                                        });
                                    },
                                    ExternalLinkIcon { class: "w-4 h-4 shrink-0".to_string() }
                                    "Open Thread"
                                }
                            }
                            button {
                                r#type: "button",
                                class: MENU_ITEM_CLASS,
                                onclick: move |_| {
                                    show_menu.set(false);
                                    let origin = get_canonical_external_origin();
                                    let url = format!("{origin}/community/{naddr_for_copy}/post/{post_id_for_copy}");
                                    spawn(async move {
                                        let _ = crate::platform::clipboard::copy_to_clipboard(&url).await;
                                        push_notice(UserNotice::General {
                                            level: NoticeLevel::Success,
                                            title: "Link copied".to_string(),
                                            body: "Copied post link to clipboard.".to_string(),
                                        });
                                    });
                                },
                                CopyIcon { class: "w-4 h-4 shrink-0".to_string() }
                                "Copy Link"
                            }
                            if is_moderator && has_signer {
                                if matches!(post.approval_status, ApprovalStatus::Pending) {
                                    button {
                                        r#type: "button",
                                        class: MENU_ITEM_CLASS,
                                        onclick: move |_| {
                                            show_menu.set(false);
                                            handle_approve.call(());
                                        },
                                        CheckIcon { class: "w-4 h-4 text-emerald-500 shrink-0".to_string() }
                                        "Approve Post"
                                    }
                                }
                                if post.is_top_level {
                                    button {
                                        r#type: "button",
                                        class: MENU_ITEM_CLASS,
                                        onclick: handle_toggle_pin,
                                        PinIcon { class: "w-4 h-4 text-primary shrink-0".to_string(), filled: is_pinned }
                                        if is_pinned { "Unpin Post" } else { "Pin Post" }
                                    }
                                }
                                if !matches!(post.approval_status, ApprovalStatus::Removed(_)) {
                                    button {
                                        r#type: "button",
                                        class: "{MENU_ITEM_CLASS} text-destructive",
                                        onclick: move |_| {
                                            show_menu.set(false);
                                            show_remove_dialog.set(true);
                                        },
                                        TrashOutlineIcon { class: "w-4 h-4 shrink-0".to_string() }
                                        "Remove Post"
                                    }
                                }
                                if !author_is_mod {
                                    button {
                                        r#type: "button",
                                        class: "{MENU_ITEM_CLASS} text-destructive",
                                        onclick: move |_| {
                                            show_menu.set(false);
                                            show_ban_confirm.set(true);
                                        },
                                        XCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                        "Ban Author"
                                    }
                                }
                            }
                            if has_signer {
                                button {
                                    r#type: "button",
                                    class: "{MENU_ITEM_CLASS} text-destructive",
                                    onclick: move |_| {
                                        show_menu.set(false);
                                        show_report_modal.set(true);
                                    },
                                    FlagIcon { class: "w-4 h-4 shrink-0".to_string() }
                                    "Report Post"
                                }
                            }
                        }
                    }
                }
            }

            NoteFollowReportBanner { event_id: post.id.clone() }

            // Optional post title
            if let Some(ref post_title) = post.title
                && !post_title.trim().is_empty()
            {
                h3 { class: "text-base font-bold text-foreground mb-1.5 leading-snug",
                    "{post_title}"
                }
            }

            // Content body
            div { class: "mb-3 text-sm leading-relaxed",
                SensitiveGuard {
                    reason: content_warning,
                    RichContent {
                        content: post.content.clone(),
                        tags: post.event.tags.iter().cloned().collect(),
                        interactive_media: true,
                    }
                }
            }

            // Actions row
            if show_actions {
                div {
                    class: "flex items-center gap-4 text-xs text-muted-foreground pt-1",
                    onclick: move |e: MouseEvent| e.stop_propagation(),

                    // Reply
                    if has_signer {
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 hover:text-primary transition cursor-pointer",
                            onclick: move |_| show_reply_composer.set(true),
                            CommentIcon { class: "w-4 h-4".to_string() }
                            if reply_count > 0 { "{reply_count}" } else { "Reply" }
                        }
                    } else if reply_count > 0 {
                        span { class: "inline-flex items-center gap-1.5",
                            CommentIcon { class: "w-4 h-4".to_string() }
                            "{reply_count}"
                        }
                    }

                    // Like
                    if has_signer {
                        button {
                            r#type: "button",
                            class: if *reaction.is_liked.read() {
                                "inline-flex items-center gap-1.5 text-rose-500 transition disabled:opacity-50 cursor-pointer"
                            } else {
                                "inline-flex items-center gap-1.5 hover:text-rose-500 transition disabled:opacity-50 cursor-pointer"
                            },
                            disabled: matches!(*reaction.state.read(), ReactionState::Pending),
                            onclick: move |_| reaction.toggle_like.call(()),
                            HeartIcon {
                                class: "w-4 h-4".to_string(),
                                filled: *reaction.is_liked.read(),
                            }
                            if *reaction.like_count.read() > 0 {
                                "{reaction.like_count}"
                            }
                        }
                    } else if *reaction.like_count.read() > 0 {
                        span { class: "inline-flex items-center gap-1.5",
                            HeartIcon { class: "w-4 h-4".to_string(), filled: false }
                            "{reaction.like_count}"
                        }
                    }

                    // Zap
                    if has_signer {
                        button {
                            r#type: "button",
                            class: if zap_amount > 0 {
                                "inline-flex items-center gap-1.5 text-amber-500 transition cursor-pointer"
                            } else {
                                "inline-flex items-center gap-1.5 hover:text-amber-500 transition cursor-pointer"
                            },
                            onclick: move |_| show_zap_modal.set(true),
                            ZapIcon {
                                class: "w-4 h-4".to_string(),
                                filled: zap_amount > 0,
                            }
                            if zap_amount > 0 {
                                "{format_sats_human(zap_amount)}"
                            } else {
                                "Zap"
                            }
                        }
                    } else if zap_amount > 0 {
                        span { class: "inline-flex items-center gap-1.5 text-amber-500",
                            ZapIcon { class: "w-4 h-4".to_string(), filled: true }
                            "{format_sats_human(zap_amount)}"
                        }
                    }
                }
            }

            // Inline moderation bar (Pending queue & Mod Center)
            if show_moderation && is_moderator && has_signer {
                div {
                    class: "flex items-center gap-2 pt-3 mt-3 border-t border-border/70",
                    onclick: move |e: MouseEvent| e.stop_propagation(),
                    if matches!(post.approval_status, ApprovalStatus::Pending) {
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg bg-emerald-600 hover:bg-emerald-700 text-white text-xs font-semibold transition disabled:opacity-50 cursor-pointer",
                            disabled: *approving.read(),
                            onclick: move |_| handle_approve.call(()),
                            CheckIcon { class: "w-3.5 h-3.5".to_string() }
                            if *approving.read() { "Approving…" } else { "Approve" }
                        }
                    }
                    if !matches!(post.approval_status, ApprovalStatus::Removed(_)) {
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg bg-destructive/12 hover:bg-destructive/20 text-destructive text-xs font-semibold transition cursor-pointer",
                            onclick: move |_| show_remove_dialog.set(true),
                            TrashOutlineIcon { class: "w-3.5 h-3.5".to_string() }
                            "Remove"
                        }
                    }
                }
            }
        }

        // Remove Post Modal
        if *show_remove_dialog.read() {
            Modal {
                open: show_remove_dialog,
                on_close: move |_| show_remove_dialog.set(false),
                size: ModalSize::Sm,
                div { class: "p-5 space-y-4",
                    DialogTitle { class: "text-base font-bold", "Remove Post" }
                    p { class: "text-sm text-muted-foreground",
                        "Publish a NIP-72 removal (kind 4551) to hide this post from the community feed."
                    }
                    textarea {
                        class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm min-h-[84px] resize-y focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                        placeholder: "Optional reason (visible to moderators & author)…",
                        value: "{remove_reason}",
                        disabled: *removing.read(),
                        oninput: move |e| remove_reason.set(e.value()),
                    }
                    div { class: "flex items-center justify-end gap-2",
                        button {
                            r#type: "button",
                            class: "px-3.5 py-2 rounded-xl border border-border hover:bg-accent text-sm font-medium cursor-pointer",
                            disabled: *removing.read(),
                            onclick: move |_| show_remove_dialog.set(false),
                            "Cancel"
                        }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 rounded-xl bg-destructive hover:bg-destructive/90 text-destructive-foreground text-sm font-semibold disabled:opacity-50 cursor-pointer",
                            disabled: *removing.read(),
                            onclick: handle_remove,
                            if *removing.read() { "Removing…" } else { "Remove Post" }
                        }
                    }
                }
            }
        }

        // Ban Author Confirm Modal
        if *show_ban_confirm.read() {
            ConfirmModal {
                title: format!("Ban {}?", author_name),
                message: "This adds the author to the community ban list (kind 34553) and hides their posts from approved feeds.".to_string(),
                confirm_text: Some("Ban Author".to_string()),
                cancel_text: Some("Cancel".to_string()),
                on_confirm: handle_confirm_ban,
                on_cancel: move |_| show_ban_confirm.set(false),
            }
        }

        // Zap Modal (tagged with community `a`-tag + community relays)
        if *show_zap_modal.read() {
            ZapModal {
                recipient_pubkey: post.pubkey.clone(),
                recipient_name: author_name.clone(),
                lud16: profile.as_ref().and_then(|p| p.lud16.clone()),
                lud06: profile.as_ref().and_then(|p| p.lud06.clone()),
                event_id: Some(post.id.clone()),
                relay_hints: {
                    let urls = community.all_relay_urls();
                    (!urls.is_empty()).then_some(urls)
                },
                extra_tags: vec![Tag::custom("a", vec![community.a_tag.clone()])],
                on_close: move |_| show_zap_modal.set(false),
            }
        }

        // Report Modal (tagged with community `a`-tag + BUD-09 hashes)
        if *show_report_modal.read() {
            ReportModal {
                event_id: post.id.clone(),
                author_pubkey: post.pubkey.clone(),
                blob_hashes: extract_blob_hashes(&post.event),
                community_a_tag: Some(community.a_tag.clone()),
                on_close: move |_| show_report_modal.set(false),
            }
        }

        // Reply Composer Modal
        if *show_reply_composer.read() {
            CommunityPostComposer {
                community: community.clone(),
                reply_to: Some(post.clone()),
                on_close: move |_| show_reply_composer.set(false),
                on_success: move |event_id: String| {
                    show_reply_composer.set(false);
                    if let Some(ref cb) = on_reply_success {
                        cb.call(event_id);
                    }
                },
            }
        }
    }
}

/// Approval status badge component (theme-semantic tokens).
#[component]
pub fn ApprovalBadge(status: ApprovalStatus) -> Element {
    match status {
        ApprovalStatus::AutoApproved(reason) => {
            let (label, icon) = match reason {
                AutoApprovalReason::Owner => ("Owner", "crown"),
                AutoApprovalReason::Moderator => ("Mod", "shield"),
                AutoApprovalReason::ApprovedMember => ("Member", "star"),
            };
            rsx! {
                span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 border border-emerald-500/25 text-[11px] font-medium",
                    if icon == "crown" {
                        CrownIcon { class: "w-3 h-3".to_string() }
                    } else if icon == "shield" {
                        ShieldIcon { class: "w-3 h-3".to_string() }
                    } else {
                        StarIcon { class: "w-3 h-3".to_string() }
                    }
                    "{label}"
                }
            }
        }
        ApprovalStatus::Approved(_) => {
            rsx! {
                span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-primary/12 text-primary border border-primary/25 text-[11px] font-medium",
                    CheckIcon { class: "w-3 h-3".to_string() }
                    "Approved"
                }
            }
        }
        ApprovalStatus::Pending => {
            rsx! {
                span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-amber-500/12 text-amber-700 dark:text-amber-300 border border-amber-500/25 text-[11px] font-medium",
                    ClockIcon { class: "w-3 h-3".to_string() }
                    "Pending"
                }
            }
        }
        ApprovalStatus::Removed(removal) => {
            rsx! {
                span {
                    class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-destructive/12 text-destructive border border-destructive/25 text-[11px] font-medium",
                    title: "{removal.reason.as_deref().unwrap_or(\"No reason provided\")}",
                    TrashOutlineIcon { class: "w-3 h-3".to_string() }
                    "Removed"
                }
            }
        }
    }
}

/// User role badge component (theme-semantic tokens).
#[component]
pub fn UserRoleBadge(role: UserRole) -> Element {
    match role {
        UserRole::Owner => rsx! {
            span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-violet-500/15 text-violet-700 dark:text-violet-300 border border-violet-500/25 text-[11px] font-medium",
                CrownIcon { class: "w-3 h-3".to_string() }
                "Owner"
            }
        },
        UserRole::Moderator => rsx! {
            span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-primary/12 text-primary border border-primary/25 text-[11px] font-medium",
                ShieldIcon { class: "w-3 h-3".to_string() }
                "Mod"
            }
        },
        UserRole::ApprovedMember => rsx! {
            span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 border border-emerald-500/25 text-[11px] font-medium",
                StarIcon { class: "w-3 h-3".to_string() }
                "Member"
            }
        },
        UserRole::Pending => rsx! {
            span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-amber-500/12 text-amber-700 dark:text-amber-300 border border-amber-500/25 text-[11px] font-medium",
                ClockIcon { class: "w-3 h-3".to_string() }
                "Pending"
            }
        },
        UserRole::Declined => rsx! {
            span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-destructive/12 text-destructive border border-destructive/25 text-[11px] font-medium",
                XCircleIcon { class: "w-3 h-3".to_string() }
                "Declined"
            }
        },
        UserRole::Visitor => rsx! {
            span { class: "inline-flex items-center px-2 py-0.5 rounded-full bg-muted text-muted-foreground text-[11px] font-medium",
                "Visitor"
            }
        },
    }
}

/// Loading skeleton for CommunityPostCard
#[component]
pub fn CommunityPostCardSkeleton() -> Element {
    rsx! {
        div { class: "p-4 rounded-2xl border border-border/80 bg-card animate-pulse",
            div { class: "flex items-center gap-2.5 mb-3",
                div { class: "w-9 h-9 rounded-full bg-muted" }
                div {
                    div { class: "h-4 w-28 bg-muted rounded mb-1.5" }
                    div { class: "h-3 w-16 bg-muted rounded" }
                }
            }
            div { class: "space-y-2 mb-3",
                div { class: "h-4 bg-muted rounded w-full" }
                div { class: "h-4 bg-muted rounded w-5/6" }
                div { class: "h-4 bg-muted rounded w-2/3" }
            }
            div { class: "flex gap-4",
                div { class: "h-4 w-12 bg-muted rounded" }
                div { class: "h-4 w-12 bg-muted rounded" }
                div { class: "h-4 w-12 bg-muted rounded" }
            }
        }
    }
}
