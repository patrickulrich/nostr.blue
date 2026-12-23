//! Community Card & Membership Action Components (NIP-72)
//!
//! Displays NIP-72 moderated communities in Discover, My Communities, Pinned,
//! Moderating, and rich note-embed contexts with reactive pin state, join/leave
//! modals (`4552`/`4553`), WoT cues, and semantic design tokens.

use super::post_card::UserRoleBadge;
use crate::components::icons::{
    ArrowRightLineIcon, ChevronRightAlt2Icon, CloseIcon, PinIcon, ShieldIcon, UsersIcon,
};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::note_card::NoteFollowReportBanner;
use crate::components::wot::WotAuthorCue;
use crate::components::{ConfirmModal, Modal, ResilientImage};
use crate::routes::Route;
use crate::stores::auth_store;
use crate::stores::community_store::{
    membership_status_to_role, submit_join_request, submit_leave_request, Community,
    CommunityWithMembership, MembershipStatus,
};
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::pinned_communities::{is_community_pinned, pin_community, unpin_community};
use crate::stores::ui::notices::{push_notice, NoticeLevel, UserNotice};
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;

#[derive(Props, Clone, PartialEq, Debug)]
pub struct CommunityCardData {
    pub a_tag: String,
    pub naddr: String,
    pub pubkey: String,
    pub event_id: String,
    pub name: Option<String>,
    pub description: Option<String>,
    pub image: Option<String>,
    pub banner: Option<String>,
    pub d_tag: String,
    pub categories: Vec<String>,
    pub moderators: Vec<String>,
}

impl From<&Community> for CommunityCardData {
    fn from(c: &Community) -> Self {
        Self {
            a_tag: c.a_tag.clone(),
            naddr: c.naddr.clone(),
            pubkey: c.pubkey.clone(),
            event_id: c.id.clone(),
            name: c.name.clone(),
            description: c.description.clone(),
            image: c.image.clone(),
            banner: c.banner.clone(),
            d_tag: c.d_tag.clone(),
            categories: c.categories.clone(),
            moderators: c.moderators.clone(),
        }
    }
}

impl From<Community> for CommunityCardData {
    fn from(c: Community) -> Self {
        Self {
            a_tag: c.a_tag,
            naddr: c.naddr,
            pubkey: c.pubkey,
            event_id: c.id,
            name: c.name,
            description: c.description,
            image: c.image,
            banner: c.banner,
            d_tag: c.d_tag,
            categories: c.categories,
            moderators: c.moderators,
        }
    }
}

/// Interactive Join / Leave / Status button supporting optional join request notes (`4552`)
/// and leave requests (`4553`).
#[component]
pub fn JoinButton(
    community: Community,
    membership_status: MembershipStatus,
    #[props(default = false)] compact: bool,
) -> Element {
    let mut is_loading = use_signal(|| false);
    let mut show_join_modal = use_signal(|| false);
    let mut show_leave_confirm = use_signal(|| false);
    let mut join_note = use_signal(String::new);
    let mut error_msg = use_signal(|| Option::<String>::None);
    let has_signer = *HAS_SIGNER.read();
    let is_logged_in = auth_store::get_pubkey().is_some();

    let community_for_join = community.clone();
    let handle_submit_join = move |_| {
        if *is_loading.peek() {
            return;
        }
        let comm = community_for_join.clone();
        let note_text = join_note.read().trim().to_string();
        is_loading.set(true);
        error_msg.set(None);
        spawn(async move {
            let reason = if note_text.is_empty() {
                None
            } else {
                Some(note_text.as_str())
            };
            match submit_join_request(&comm, reason).await {
                Ok(_) => {
                    show_join_modal.set(false);
                    join_note.set(String::new());
                    push_notice(UserNotice::General {
                        level: NoticeLevel::Success,
                        title: "Join request sent".to_string(),
                        body: format!(
                            "Moderators of {} will review your request.",
                            comm.display_name()
                        ),
                    });
                }
                Err(e) => {
                    error_msg.set(Some(e));
                }
            }
            is_loading.set(false);
        });
    };

    let community_for_leave = community.clone();
    let handle_confirm_leave = move |_| {
        if *is_loading.peek() {
            return;
        }
        let comm = community_for_leave.clone();
        show_leave_confirm.set(false);
        is_loading.set(true);
        error_msg.set(None);
        spawn(async move {
            match submit_leave_request(&comm, None).await {
                Ok(_) => {
                    push_notice(UserNotice::General {
                        level: NoticeLevel::Info,
                        title: "Left community".to_string(),
                        body: format!("Sent leave request for {}.", comm.display_name()),
                    });
                }
                Err(e) => {
                    error_msg.set(Some(e));
                }
            }
            is_loading.set(false);
        });
    };

    let size_cls = if compact {
        "px-3 py-1.5 text-xs"
    } else {
        "px-4 py-2 text-sm"
    };

    let comm_title = community.display_name().to_string();

    rsx! {
        div { class: "inline-flex flex-col items-start",
            match &membership_status {
                MembershipStatus::Owner => rsx! {
                    span { class: "inline-flex items-center gap-1 rounded-lg font-medium bg-violet-500/15 text-violet-700 dark:text-violet-300 border border-violet-500/25 {size_cls}",
                        "Owner"
                    }
                },
                MembershipStatus::Moderator => rsx! {
                    span { class: "inline-flex items-center gap-1 rounded-lg font-medium bg-blue-500/15 text-blue-700 dark:text-blue-300 border border-blue-500/25 {size_cls}",
                        "Moderator"
                    }
                },
                MembershipStatus::Member => rsx! {
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 rounded-lg font-medium bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 border border-emerald-500/30 hover:bg-destructive/15 hover:text-destructive hover:border-destructive/30 transition cursor-pointer {size_cls}",
                        title: "Click to leave community",
                        disabled: *is_loading.read() || !has_signer,
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            show_leave_confirm.set(true);
                        },
                        if *is_loading.read() { "Leaving…" } else { "Member" }
                    }
                },
                MembershipStatus::Pending { .. } => rsx! {
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 rounded-lg font-medium bg-amber-500/15 text-amber-700 dark:text-amber-300 border border-amber-500/30 hover:bg-destructive/15 hover:text-destructive hover:border-destructive/30 transition cursor-pointer {size_cls}",
                        title: "Click to cancel join request",
                        disabled: *is_loading.read() || !has_signer,
                        onclick: move |e: MouseEvent| {
                            e.stop_propagation();
                            show_leave_confirm.set(true);
                        },
                        if *is_loading.read() { "Cancelling…" } else { "Pending" }
                    }
                },
                MembershipStatus::Declined { .. } => rsx! {
                    span { class: "inline-flex items-center rounded-lg font-medium bg-destructive/12 text-destructive border border-destructive/25 {size_cls}",
                        "Declined"
                    }
                },
                MembershipStatus::Banned { .. } => rsx! {
                    span { class: "inline-flex items-center rounded-lg font-medium bg-destructive/15 text-destructive border border-destructive/30 opacity-80 {size_cls}",
                        "Banned"
                    }
                },
                MembershipStatus::None => {
                    if !is_logged_in || !has_signer {
                        rsx! {
                            button {
                                r#type: "button",
                                disabled: true,
                                class: "inline-flex items-center rounded-lg font-medium bg-muted text-muted-foreground cursor-not-allowed opacity-70 {size_cls}",
                                if !is_logged_in { "Sign in to join" } else { "Signer required" }
                            }
                        }
                    } else {
                        rsx! {
                            button {
                                r#type: "button",
                                disabled: *is_loading.read(),
                                class: "inline-flex items-center rounded-lg font-medium bg-primary hover:bg-primary/90 text-primary-foreground transition cursor-pointer disabled:opacity-60 {size_cls}",
                                onclick: move |e: MouseEvent| {
                                    e.stop_propagation();
                                    error_msg.set(None);
                                    show_join_modal.set(true);
                                },
                                if *is_loading.read() { "Joining…" } else { "Join" }
                            }
                        }
                    }
                }
            }
            if let Some(err) = error_msg.read().as_ref() {
                p { class: "text-xs text-destructive mt-1", "{err}" }
            }
        }

        if *show_join_modal.read() {
            Modal {
                open: show_join_modal,
                on_close: move |_| show_join_modal.set(false),
                size: ModalSize::Sm,
                div { class: "p-5 space-y-4",
                    div { class: "flex items-center justify-between gap-2",
                        DialogTitle { class: "text-base font-semibold",
                            "Join {comm_title}"
                        }
                        button {
                            r#type: "button",
                            class: "p-1 rounded-lg hover:bg-accent text-muted-foreground hover:text-foreground cursor-pointer",
                            aria_label: "Close",
                            onclick: move |_| show_join_modal.set(false),
                            CloseIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                    p { class: "text-sm text-muted-foreground",
                        "Send a membership request (NIP-72 kind 4552) to the moderators of this community. Approved members can post without waiting for manual review."
                    }
                    div { class: "space-y-1.5",
                        label { class: "text-xs font-medium text-muted-foreground",
                            "Note to moderators (optional)"
                        }
                        textarea {
                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-sm min-h-[84px] resize-y focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                            placeholder: "Introduce yourself or share why you'd like to join…",
                            value: "{join_note}",
                            disabled: *is_loading.read(),
                            oninput: move |e| join_note.set(e.value()),
                        }
                    }
                    if let Some(err) = error_msg.read().as_ref() {
                        div { class: "p-2.5 rounded-lg bg-destructive/10 border border-destructive/25 text-xs text-destructive",
                            "{err}"
                        }
                    }
                    div { class: "flex items-center justify-end gap-2 pt-1",
                        button {
                            r#type: "button",
                            class: "px-3.5 py-2 rounded-xl border border-border hover:bg-accent text-sm font-medium transition cursor-pointer",
                            disabled: *is_loading.read(),
                            onclick: move |_| show_join_modal.set(false),
                            "Cancel"
                        }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 rounded-xl bg-primary hover:bg-primary/90 text-primary-foreground text-sm font-medium transition disabled:opacity-60 cursor-pointer",
                            disabled: *is_loading.read(),
                            onclick: handle_submit_join,
                            if *is_loading.read() { "Sending…" } else { "Send Request" }
                        }
                    }
                }
            }
        }

        if *show_leave_confirm.read() {
            ConfirmModal {
                title: format!("Leave {}?", community.display_name()),
                message: "This publishes a NIP-72 leave request (kind 4553) to notify the community moderators.".to_string(),
                confirm_text: Some("Leave".to_string()),
                cancel_text: Some("Stay".to_string()),
                on_confirm: handle_confirm_leave,
                on_cancel: move |_| show_leave_confirm.set(false),
            }
        }
    }
}

/// Reactive pin/unpin toggle button reading `PINNED_COMMUNITIES` directly (no stale local copy).
#[component]
pub fn PinCommunityButton(a_tag: String) -> Element {
    let is_pinned = is_community_pinned(&a_tag);
    let mut is_loading = use_signal(|| false);
    let has_signer = *HAS_SIGNER.read();
    let is_logged_in = auth_store::get_pubkey().is_some();
    let a_tag_for_click = a_tag.clone();

    if !is_logged_in {
        return rsx! {};
    }

    rsx! {
        button {
            r#type: "button",
            class: if is_pinned {
                "p-1.5 rounded-lg hover:bg-accent text-primary transition cursor-pointer disabled:opacity-50"
            } else {
                "p-1.5 rounded-lg hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50"
            },
            title: if is_pinned { "Unpin community" } else { "Pin community" },
            aria_label: if is_pinned { "Unpin community" } else { "Pin community" },
            disabled: *is_loading.read() || !has_signer,
            onclick: move |evt: MouseEvent| {
                evt.stop_propagation();
                evt.prevent_default();
                if *is_loading.peek() || !has_signer {
                    return;
                }
                let target = a_tag_for_click.clone();
                let currently_pinned = is_pinned;
                is_loading.set(true);
                spawn(async move {
                    let result = if currently_pinned {
                        unpin_community(target).await
                    } else {
                        pin_community(target).await
                    };
                    if let Err(e) = result {
                        push_notice(UserNotice::General {
                            level: NoticeLevel::Error,
                            title: "Pin update failed".to_string(),
                            body: e,
                        });
                    }
                    is_loading.set(false);
                });
            },
            PinIcon { class: "w-4 h-4".to_string(), filled: is_pinned }
        }
    }
}

/// Admin badge showing pending request count
#[component]
fn AdminBadge(count: u32) -> Element {
    if count == 0 {
        return rsx! {};
    }
    let title = if count == 1 {
        "1 pending join request".to_string()
    } else {
        format!("{count} pending join requests")
    };
    rsx! {
        span {
            class: "px-1.5 py-0.5 bg-primary text-primary-foreground rounded-full text-[11px] font-semibold",
            title: "{title}",
            "{count}"
        }
    }
}

/// Community card with banner, avatar, WoT cue, membership status, pin toggle, and join CTA.
#[component]
pub fn CommunityCardWithMembership(data: CommunityWithMembership) -> Element {
    let community = &data.community;
    let membership_status = &data.membership_status;
    let pending_count = data.pending_request_count;
    let show_role_badge = !matches!(membership_status, MembershipStatus::None);
    let role = membership_status_to_role(membership_status);
    let banner_url = community
        .banner
        .as_ref()
        .filter(|u| is_valid_http_url(u))
        .cloned();
    let image_url = community
        .image
        .as_ref()
        .filter(|u| is_valid_http_url(u))
        .cloned();
    let display_name = community.display_name().to_string();
    let border_accent = match membership_status {
        MembershipStatus::Owner | MembershipStatus::Moderator => "border-primary/35",
        MembershipStatus::Member => "border-emerald-500/30",
        MembershipStatus::Pending { .. } => "border-amber-500/30",
        _ => "border-border",
    };

    rsx! {
        article { class: "group flex flex-col rounded-2xl border {border_accent} bg-card overflow-hidden hover:border-primary/50 hover:shadow-sm transition",
            // Cover banner strip
            Link {
                to: Route::CommunityPage {
                    naddr: community.naddr.clone(),
                },
                class: "relative block h-20 w-full bg-muted/60 overflow-hidden shrink-0",
                if let Some(ref banner) = banner_url {
                    ResilientImage {
                        url: banner.clone(),
                        alt: format!("{display_name} banner"),
                        class: "w-full h-full object-cover group-hover:scale-[1.02] transition duration-300".to_string(),
                    }
                    div { class: "absolute inset-0 bg-gradient-to-t from-black/50 via-transparent to-transparent" }
                } else {
                    div { class: "w-full h-full bg-gradient-to-br from-primary/15 via-violet-500/10 to-muted/40" }
                }
            }

            div { class: "p-4 pt-0 flex-1 flex flex-col",
                // Avatar + pin button row overlapping banner
                div { class: "flex items-end justify-between gap-2 -mt-6 mb-2.5 relative z-10",
                    Link {
                        to: Route::CommunityPage {
                            naddr: community.naddr.clone(),
                        },
                        class: "w-12 h-12 rounded-xl border-2 border-card bg-card shadow-xs overflow-hidden shrink-0 flex items-center justify-center",
                        if let Some(ref img) = image_url {
                            ResilientImage {
                                url: img.clone(),
                                alt: display_name.clone(),
                                class: "w-full h-full object-cover".to_string(),
                            }
                        } else {
                            div { class: "w-full h-full bg-gradient-to-br from-violet-500/20 to-primary/20 text-primary flex items-center justify-center",
                                UsersIcon { class: "w-5 h-5".to_string() }
                            }
                        }
                    }
                    div { class: "flex items-center gap-1 pt-6",
                        if let Some(count) = pending_count {
                            AdminBadge { count }
                        }
                        PinCommunityButton { a_tag: community.a_tag.clone() }
                    }
                }

                // Title + badges + slug
                div { class: "space-y-1 mb-2",
                    div { class: "flex items-center gap-1.5 flex-wrap",
                        Link {
                            to: Route::CommunityPage {
                                naddr: community.naddr.clone(),
                            },
                            class: "text-base font-bold text-foreground hover:text-primary transition truncate",
                            "{display_name}"
                        }
                        if show_role_badge {
                            UserRoleBadge { role: role.clone() }
                        }
                    }
                    div { class: "flex items-center gap-1.5 text-xs text-muted-foreground min-w-0",
                        span { class: "font-mono truncate", "n/{community.d_tag}" }
                        WotAuthorCue { author_pubkey: community.pubkey.clone() }
                    }
                }

                NoteFollowReportBanner { event_id: community.id.clone() }

                if let Some(ref desc) = community.description
                    && !desc.trim().is_empty()
                {
                    p { class: "text-sm text-muted-foreground mb-3 line-clamp-2", "{desc}" }
                }

                if !community.categories.is_empty() {
                    div { class: "flex items-center gap-1 flex-wrap mb-3",
                        for tag in community.categories.iter().take(3) {
                            span {
                                key: "{tag}",
                                class: "px-2 py-0.5 rounded-full bg-muted text-muted-foreground text-[11px] font-medium",
                                "#{tag}"
                            }
                        }
                    }
                }

                div { class: "mt-auto pt-3 border-t border-border/70 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        span { class: "inline-flex items-center gap-1 text-xs text-muted-foreground shrink-0",
                            ShieldIcon { class: "w-3.5 h-3.5".to_string() }
                            "{community.moderators.len() + 1}"
                        }
                        JoinButton {
                            community: community.clone(),
                            membership_status: membership_status.clone(),
                            compact: true,
                        }
                    }
                    Link {
                        to: Route::CommunityPage {
                            naddr: community.naddr.clone(),
                        },
                        class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-lg bg-secondary hover:bg-secondary/80 text-secondary-foreground font-medium transition text-xs shrink-0",
                        "Open"
                        ArrowRightLineIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                }
            }
        }
    }
}

/// Community card for lightweight/embedded discovery contexts.
#[component]
pub fn CommunityCard(community: CommunityCardData) -> Element {
    let display_name = community
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&community.d_tag)
        .to_string();
    let banner_url = community
        .banner
        .as_ref()
        .filter(|u| is_valid_http_url(u))
        .cloned();
    let image_url = community
        .image
        .as_ref()
        .filter(|u| is_valid_http_url(u))
        .cloned();

    rsx! {
        article { class: "group flex flex-col rounded-2xl border border-border bg-card overflow-hidden hover:border-primary/50 hover:shadow-sm transition",
            Link {
                to: Route::CommunityPage {
                    naddr: community.naddr.clone(),
                },
                class: "relative block h-16 w-full bg-muted/60 overflow-hidden shrink-0",
                if let Some(ref banner) = banner_url {
                    ResilientImage {
                        url: banner.clone(),
                        alt: format!("{display_name} banner"),
                        class: "w-full h-full object-cover group-hover:scale-[1.02] transition duration-300".to_string(),
                    }
                } else {
                    div { class: "w-full h-full bg-gradient-to-br from-primary/15 via-violet-500/10 to-muted/40" }
                }
            }
            div { class: "p-4 pt-0 flex-1 flex flex-col",
                div { class: "flex items-end justify-between gap-2 -mt-5 mb-2 relative z-10",
                    div { class: "w-11 h-11 rounded-xl border-2 border-card bg-card shadow-xs overflow-hidden shrink-0 flex items-center justify-center",
                        if let Some(ref img) = image_url {
                            ResilientImage {
                                url: img.clone(),
                                alt: display_name.clone(),
                                class: "w-full h-full object-cover".to_string(),
                            }
                        } else {
                            div { class: "w-full h-full bg-gradient-to-br from-violet-500/20 to-primary/20 text-primary flex items-center justify-center",
                                UsersIcon { class: "w-5 h-5".to_string() }
                            }
                        }
                    }
                    div { class: "pt-5",
                        PinCommunityButton { a_tag: community.a_tag.clone() }
                    }
                }
                h3 { class: "text-base font-bold truncate", "{display_name}" }
                div { class: "flex items-center gap-1.5 text-xs text-muted-foreground mb-2",
                    span { class: "font-mono truncate", "n/{community.d_tag}" }
                    if !community.pubkey.is_empty() {
                        WotAuthorCue { author_pubkey: community.pubkey.clone() }
                    }
                }
                if let Some(ref desc) = community.description
                    && !desc.trim().is_empty()
                {
                    p { class: "text-sm text-muted-foreground mb-3 line-clamp-2", "{desc}" }
                }
                div { class: "mt-auto pt-3 border-t border-border/70 flex items-center justify-between gap-2",
                    span { class: "inline-flex items-center gap-1 text-xs text-muted-foreground",
                        ShieldIcon { class: "w-3.5 h-3.5".to_string() }
                        "{community.moderators.len() + 1} mod"
                        if !community.moderators.is_empty() { "s" }
                    }
                    Link {
                        to: Route::CommunityPage {
                            naddr: community.naddr.clone(),
                        },
                        class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-lg bg-primary hover:bg-primary/90 text-primary-foreground font-medium transition text-xs",
                        "Open"
                        ArrowRightLineIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                }
            }
        }
    }
}

/// Rich inline embed card for NIP-72 `naddr1…` (`kind 34550`) mentions and nostr.blue URLs in notes.
#[component]
pub fn CommunityEmbedCard(community: Community) -> Element {
    let nav = navigator();
    let naddr = community.naddr.clone();
    let display_name = community.display_name().to_string();
    let banner_url = community
        .banner
        .as_ref()
        .filter(|u| is_valid_http_url(u))
        .cloned();
    let image_url = community
        .image
        .as_ref()
        .filter(|u| is_valid_http_url(u))
        .cloned();

    rsx! {
        div {
            class: "my-2 rounded-xl border border-border bg-card overflow-hidden hover:border-primary/40 hover:shadow-sm transition cursor-pointer",
            "data-embedded-note": "true",
            onclick: move |e: MouseEvent| {
                e.stop_propagation();
                if !naddr.is_empty() {
                    nav.push(Route::CommunityPage { naddr: naddr.clone() });
                }
            },
            if let Some(ref banner) = banner_url {
                div { class: "relative h-20 w-full bg-muted overflow-hidden",
                    ResilientImage {
                        url: banner.clone(),
                        alt: format!("{display_name} banner"),
                        class: "w-full h-full object-cover".to_string(),
                    }
                    div { class: "absolute inset-0 bg-gradient-to-t from-black/50 via-transparent to-transparent" }
                }
            }
            div { class: "p-3.5 flex items-start gap-3",
                div { class: "w-11 h-11 rounded-xl border border-border bg-muted/40 overflow-hidden shrink-0 flex items-center justify-center",
                    if let Some(ref img) = image_url {
                        ResilientImage {
                            url: img.clone(),
                            alt: display_name.clone(),
                            class: "w-full h-full object-cover".to_string(),
                        }
                    } else {
                        UsersIcon { class: "w-5 h-5 text-primary".to_string() }
                    }
                }
                div { class: "flex-1 min-w-0 space-y-1",
                    div { class: "flex items-center gap-1.5 flex-wrap",
                        span { class: "px-2 py-0.5 rounded-full bg-primary/12 text-primary text-[10px] font-semibold uppercase tracking-wide",
                            "Community"
                        }
                        span { class: "text-[11px] font-mono text-muted-foreground truncate",
                            "n/{community.d_tag}"
                        }
                    }
                    h4 { class: "font-semibold text-sm text-foreground truncate", "{display_name}" }
                    if let Some(ref desc) = community.description
                        && !desc.trim().is_empty()
                    {
                        p { class: "text-xs text-muted-foreground line-clamp-2", "{desc}" }
                    }
                    div { class: "pt-1 flex items-center justify-between gap-2",
                        span { class: "inline-flex items-center gap-1 text-[11px] text-muted-foreground",
                            ShieldIcon { class: "w-3 h-3".to_string() }
                            "{community.moderators.len() + 1} moderator"
                            if !community.moderators.is_empty() { "s" }
                        }
                        span { class: "px-2.5 py-0.5 rounded-full bg-primary/12 text-primary text-[11px] font-semibold",
                            "Open Community"
                        }
                    }
                }
            }
        }
    }
}

/// Compact community card for smaller displays
#[component]
pub fn CommunityCardCompact(community: Community) -> Element {
    let display_name = community.display_name().to_string();
    rsx! {
        Link {
            to: Route::CommunityPage {
                naddr: community.naddr.clone(),
            },
            class: "flex items-center gap-3 p-3 rounded-xl hover:bg-accent transition",
            if let Some(image_url) = community.image.as_ref().filter(|u| is_valid_http_url(u)) {
                ResilientImage {
                    class: "w-10 h-10 rounded-xl object-cover shrink-0".to_string(),
                    url: image_url.clone(),
                    alt: display_name.clone(),
                }
            } else {
                div { class: "w-10 h-10 rounded-xl bg-gradient-to-br from-violet-500/20 to-primary/20 text-primary flex items-center justify-center shrink-0",
                    UsersIcon { class: "w-5 h-5".to_string() }
                }
            }
            div { class: "flex-1 min-w-0",
                h4 { class: "font-medium text-sm truncate", "{display_name}" }
                p { class: "text-xs text-muted-foreground",
                    "{community.moderators.len() + 1} moderator"
                    if !community.moderators.is_empty() { "s" }
                }
            }
            ChevronRightAlt2Icon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
        }
    }
}

/// Loading skeleton for CommunityCard
#[component]
pub fn CommunityCardSkeleton() -> Element {
    rsx! {
        div { class: "rounded-2xl border border-border bg-card overflow-hidden animate-pulse",
            div { class: "h-20 w-full bg-muted/70" }
            div { class: "p-4 pt-0",
                div { class: "flex items-end justify-between -mt-6 mb-3",
                    div { class: "w-12 h-12 rounded-xl bg-muted border-2 border-card" }
                    div { class: "w-6 h-6 rounded-lg bg-muted" }
                }
                div { class: "h-5 w-36 bg-muted rounded mb-2" }
                div { class: "h-3 w-24 bg-muted rounded mb-3" }
                div { class: "space-y-1.5 mb-4",
                    div { class: "h-3.5 bg-muted rounded w-full" }
                    div { class: "h-3.5 bg-muted rounded w-3/4" }
                }
                div { class: "pt-3 border-t border-border/70 flex items-center justify-between",
                    div { class: "h-7 w-20 bg-muted rounded-lg" }
                    div { class: "h-7 w-16 bg-muted rounded-lg" }
                }
            }
        }
    }
}
