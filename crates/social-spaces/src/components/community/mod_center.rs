//! Community Moderation Center (`CommunityModCenter`)
//!
//! Inline 5-tab moderation hub for NIP-72 community owners & moderators:
//! - **Pending Posts**: review, batch-approve (`4550`), or remove (`4551`)
//! - **Join Requests**: approve (`34551`) or decline (`34552`) incoming `4552` requests
//! - **Reports**: inspect NIP-56 `1984` reports, close (`4554`), open target post, or ban author
//! - **Members**: manage Approved (`34551`), Declined (`34552`), and Banned (`34553`) lists
//! - **Settings**: quick link to edit `34550` definition & inspect community relays/rules

use crate::components::icons::{
    CheckIcon, CloseIcon, EditIcon, ExternalLinkIcon, FlagIcon, PlusIcon, RefreshIcon,
    SettingsIcon, ShieldIcon, TrashOutlineIcon, UsersIcon, XCircleIcon,
};
use crate::components::wot::WotAuthorCue;
use crate::components::{CommunityPostCard, UserAvatar};
use crate::stores::auth_store;
use crate::stores::community_store::{
    add_approved_member, approve_join_request, approve_post, ban_member, close_report,
    decline_join_request, fetch_approved_members, fetch_banned_members,
    fetch_community_join_requests, fetch_community_reports, fetch_declined_members,
    remove_approved_member, remove_declined_member, unban_member, Community, CommunityPost,
    CommunityReport, JoinRequest, APPROVED_MEMBERS_CACHE, BANNED_MEMBERS_CACHE,
    COMMUNITY_REPORTS_CACHE, DECLINED_MEMBERS_CACHE, PENDING_JOIN_REQUESTS_CACHE,
};
use crate::stores::entity_store::EntityStoreExt;
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::profiles::{self, fetch_profiles_batch, get_profile_tracked};
use crate::stores::ui::notices::{push_notice, NoticeLevel, UserNotice};
use crate::utils::format::{format_npub_short, format_relative_time_or};
use crate::utils::nips::nip19::parse_pubkey;
use crate::utils::nips::nip19_urls::profile_route_id;
use dioxus::prelude::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ModTab {
    PendingPosts,
    RemovedPosts,
    JoinRequests,
    Reports,
    Members,
    Settings,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum MemberListTab {
    Approved,
    Declined,
    Banned,
}

#[component]
pub fn CommunityModCenter(
    community: Community,
    pending_posts: Vec<CommunityPost>,
    #[props(default)] removed_posts: Vec<CommunityPost>,
    on_close: EventHandler<()>,
    on_updated: EventHandler<()>,
) -> Element {
    let mut active_tab = use_signal(|| ModTab::PendingPosts);
    let mut member_subtab = use_signal(|| MemberListTab::Approved);
    let mut busy = use_signal(|| false);
    let mut member_input = use_signal(String::new);
    let mut member_error = use_signal(|| Option::<String>::None);
    let mut close_reason_map = use_signal(std::collections::HashMap::<String, String>::new);

    let has_signer = *HAS_SIGNER.read();
    let current_pk = auth_store::get_pubkey();
    let is_owner = current_pk
        .as_deref()
        .is_some_and(|pk| community.pubkey.eq_ignore_ascii_case(pk));

    // Reactive O(1) store snapshots
    let join_requests: Vec<JoinRequest> = PENDING_JOIN_REQUESTS_CACHE
        .resolve()
        .get_tracked(&community.a_tag)
        .unwrap_or_default();
    let reports: Vec<CommunityReport> = COMMUNITY_REPORTS_CACHE
        .resolve()
        .get_tracked(&community.a_tag)
        .unwrap_or_default();
    let approved_members: Vec<String> = {
        let mut list: Vec<String> = APPROVED_MEMBERS_CACHE
            .resolve()
            .get_tracked(&community.a_tag)
            .unwrap_or_default()
            .into_iter()
            .collect();
        list.sort();
        list
    };
    let declined_members: Vec<String> = {
        let mut list: Vec<String> = DECLINED_MEMBERS_CACHE
            .resolve()
            .get_tracked(&community.a_tag)
            .unwrap_or_default()
            .into_iter()
            .collect();
        list.sort();
        list
    };
    let banned_members: Vec<String> = {
        let mut list: Vec<String> = BANNED_MEMBERS_CACHE
            .resolve()
            .get_tracked(&community.a_tag)
            .unwrap_or_default()
            .into_iter()
            .collect();
        list.sort();
        list
    };

    // Preload profiles for join requests, reports, and members
    let comm_a_tag_eff = community.a_tag.clone();
    let pks_to_fetch: Vec<String> = {
        let mut set = std::collections::HashSet::new();
        for r in &join_requests {
            set.insert(r.user_pubkey.clone());
        }
        for rep in &reports {
            set.insert(rep.reporter_pubkey.clone());
            if let Some(ref tpk) = rep.target_pubkey {
                set.insert(tpk.clone());
            }
        }
        for pk in approved_members
            .iter()
            .chain(declined_members.iter())
            .chain(banned_members.iter())
            .take(50)
        {
            set.insert(pk.clone());
        }
        set.into_iter().collect()
    };
    let pks_len = pks_to_fetch.len();
    use_effect(use_reactive((&comm_a_tag_eff, &pks_len), move |(_, len)| {
        if len > 0 {
            let batch = pks_to_fetch.clone();
            spawn(async move {
                let _ = fetch_profiles_batch(batch).await;
            });
        }
    }));

    let open_reports_count = reports.iter().filter(|r| !r.is_closed()).count();
    let cur_tab = *active_tab.read();
    let cur_member_tab = *member_subtab.read();

    let comm_for_refresh = community.clone();
    let handle_refresh_all = move |_| {
        if *busy.peek() {
            return;
        }
        let c = comm_for_refresh.clone();
        busy.set(true);
        spawn(async move {
            let _ = futures::join!(
                fetch_approved_members(&c),
                fetch_declined_members(&c),
                fetch_banned_members(&c),
                fetch_community_join_requests(&c),
                fetch_community_reports(&c),
            );
            on_updated.call(());
            busy.set(false);
        });
    };

    let comm_for_batch = community.clone();
    let pending_for_batch = pending_posts.clone();
    let handle_batch_approve = move |_| {
        if *busy.peek() || !has_signer {
            return;
        }
        let c = comm_for_batch.clone();
        let list = pending_for_batch.clone();
        busy.set(true);
        spawn(async move {
            let mut ok_count = 0usize;
            for post in &list {
                if approve_post(&c, post).await.is_ok() {
                    ok_count += 1;
                }
            }
            push_notice(UserNotice::General {
                level: NoticeLevel::Success,
                title: "Batch approval complete".to_string(),
                body: format!("Approved {ok_count} of {} pending posts.", list.len()),
            });
            on_updated.call(());
            busy.set(false);
        });
    };

    let comm_for_add_member = community.clone();
    let handle_add_member = move |_| {
        let raw = member_input.read().trim().to_string();
        if raw.is_empty() || *busy.peek() || !has_signer {
            return;
        }
        let Some(pk) = parse_pubkey(&raw) else {
            member_error.set(Some(
                "Enter a valid npub1…, nprofile1…, or 64-character hex pubkey.".to_string(),
            ));
            return;
        };
        let hex = pk.to_hex();
        let c = comm_for_add_member.clone();
        let tab = *member_subtab.peek();
        busy.set(true);
        member_error.set(None);
        spawn(async move {
            let res = match tab {
                MemberListTab::Approved => add_approved_member(&c, &hex).await,
                MemberListTab::Declined => decline_join_request(&c, &hex, None).await,
                MemberListTab::Banned => ban_member(&c, &hex, None).await,
            };
            match res {
                Ok(_) => {
                    member_input.set(String::new());
                    push_notice(UserNotice::General {
                        level: NoticeLevel::Success,
                        title: "Member list updated".to_string(),
                        body: format!("Updated list for {}.", format_npub_short(&hex)),
                    });
                    on_updated.call(());
                }
                Err(e) => member_error.set(Some(e)),
            }
            busy.set(false);
        });
    };

    rsx! {
        div { class: "rounded-2xl border border-border bg-card overflow-hidden",
            // Header
            div { class: "px-4 py-3.5 border-b border-border flex items-center justify-between gap-2 bg-muted/20",
                div { class: "flex items-center gap-2 min-w-0",
                    ShieldIcon { class: "w-4 h-4 text-primary shrink-0".to_string() }
                    h2 { class: "text-sm font-bold truncate", "Moderation Center" }
                }
                div { class: "flex items-center gap-1.5 shrink-0",
                    button {
                        r#type: "button",
                        class: "p-1.5 rounded-lg hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                        title: "Refresh moderation queues",
                        disabled: *busy.read(),
                        onclick: handle_refresh_all,
                        RefreshIcon {
                            class: if *busy.read() {
                                "w-4 h-4 animate-spin".to_string()
                            } else {
                                "w-4 h-4".to_string()
                            },
                        }
                    }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg border border-border hover:bg-accent text-xs font-medium transition cursor-pointer",
                        onclick: move |_| on_close.call(()),
                        CloseIcon { class: "w-3.5 h-3.5".to_string() }
                        "Back to Feed"
                    }
                }
            }

            // Tab bar
            div { class: "px-4 py-2 border-b border-border flex items-center gap-1.5 overflow-x-auto scrollbar-hide",
                for (tab, label, count) in [
                    (ModTab::PendingPosts, "Pending Posts", pending_posts.len()),
                    (ModTab::RemovedPosts, "Removed", removed_posts.len()),
                    (ModTab::JoinRequests, "Join Requests", join_requests.len()),
                    (ModTab::Reports, "Reports", open_reports_count),
                    (ModTab::Members, "Members", approved_members.len()),
                    (ModTab::Settings, "Settings", 0),
                ] {
                    {
                        let active = cur_tab == tab;
                        rsx! {
                            button {
                                key: "modtab-{label}",
                                r#type: "button",
                                class: if active {
                                    "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-semibold bg-foreground text-background transition shrink-0 cursor-pointer"
                                } else {
                                    "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-medium bg-muted/60 text-muted-foreground hover:text-foreground hover:bg-accent transition shrink-0 cursor-pointer"
                                },
                                onclick: move |_| active_tab.set(tab),
                                "{label}"
                                if count > 0 {
                                    span { class: "px-1.5 py-0.2 rounded-full bg-background/20 text-[10px] font-bold",
                                        "{count}"
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Tab body
            div { class: "p-4 space-y-4",
                match cur_tab {
                    ModTab::PendingPosts => rsx! {
                        if pending_posts.is_empty() {
                            div { class: "py-10 text-center text-sm text-muted-foreground space-y-1",
                                CheckIcon { class: "w-8 h-8 text-emerald-500 mx-auto".to_string() }
                                p { class: "font-medium text-foreground", "All caught up!" }
                                p { class: "text-xs", "No posts are waiting for approval." }
                            }
                        } else {
                            div { class: "flex items-center justify-between gap-2",
                                span { class: "text-xs text-muted-foreground",
                                    "{pending_posts.len()} post"
                                    if pending_posts.len() != 1 { "s" }
                                    " awaiting approval"
                                }
                                if has_signer {
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg bg-emerald-600 hover:bg-emerald-700 text-white text-xs font-semibold transition disabled:opacity-50 cursor-pointer",
                                        disabled: *busy.read(),
                                        onclick: handle_batch_approve,
                                        CheckIcon { class: "w-3.5 h-3.5".to_string() }
                                        if *busy.read() { "Approving…" } else { "Approve All" }
                                    }
                                }
                            }
                            div { class: "space-y-3",
                                for post in pending_posts.iter() {
                                    CommunityPostCard {
                                        key: "pend-{post.id}",
                                        post: post.clone(),
                                        community: community.clone(),
                                        show_moderation: true,
                                        on_moderation_complete: move |_| on_updated.call(()),
                                    }
                                }
                            }
                        }
                    },

                    ModTab::RemovedPosts => rsx! {
                        if removed_posts.is_empty() {
                            div { class: "py-10 text-center text-sm text-muted-foreground space-y-1",
                                ShieldIcon { class: "w-8 h-8 text-muted-foreground mx-auto".to_string() }
                                p { class: "font-medium text-foreground", "No removed posts" }
                                p { class: "text-xs", "Posts removed by moderators or authored by banned members appear here." }
                            }
                        } else {
                            div { class: "space-y-3",
                                for post in removed_posts.iter() {
                                    CommunityPostCard {
                                        key: "rem-{post.id}",
                                        post: post.clone(),
                                        community: community.clone(),
                                        show_moderation: true,
                                        on_moderation_complete: move |_| on_updated.call(()),
                                    }
                                }
                            }
                        }
                    },

                    ModTab::JoinRequests => rsx! {
                        if join_requests.is_empty() {
                            div { class: "py-10 text-center text-sm text-muted-foreground space-y-1",
                                UsersIcon { class: "w-8 h-8 text-muted-foreground mx-auto".to_string() }
                                p { class: "font-medium text-foreground", "No pending join requests" }
                                p { class: "text-xs", "Incoming kind 4552 membership requests will appear here." }
                            }
                        } else {
                            div { class: "space-y-2.5",
                                for req in join_requests.iter() {
                                    {
                                        let meta = get_profile_tracked(&req.user_pubkey);
                                        let name = meta
                                            .as_ref()
                                            .and_then(profiles::display_name_or_name)
                                            .unwrap_or_else(|| format_npub_short(&req.user_pubkey));
                                        let pic = meta.as_ref().and_then(|m| m.picture.clone());
                                        let ago = format_relative_time_or(req.created_at, "just now");
                                        let comm_app = community.clone();
                                        let req_app = req.clone();
                                        let comm_dec = community.clone();
                                        let pk_dec = req.user_pubkey.clone();
                                        rsx! {
                                            div {
                                                key: "jreq-{req.id}",
                                                class: "p-3.5 rounded-xl border border-border bg-background space-y-2.5",
                                                div { class: "flex items-start justify-between gap-2",
                                                    Link {
                                                        to: crate::route_paths::address(&(profile_route_id(&req.user_pubkey))),
                                                        class: "flex items-center gap-2.5 min-w-0 hover:underline",
                                                        UserAvatar {
                                                            picture: pic,
                                                            name: name.clone(),
                                                            class: "w-9 h-9 rounded-full shrink-0".to_string(),
                                                        }
                                                        div { class: "min-w-0",
                                                            div { class: "text-sm font-semibold truncate", "{name}" }
                                                            div { class: "flex items-center gap-1.5 text-xs text-muted-foreground",
                                                                span { "{ago}" }
                                                                WotAuthorCue { author_pubkey: req.user_pubkey.clone() }
                                                            }
                                                        }
                                                    }
                                                    if has_signer {
                                                        div { class: "flex items-center gap-1.5 shrink-0",
                                                            button {
                                                                r#type: "button",
                                                                class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-lg bg-emerald-600 hover:bg-emerald-700 text-white text-xs font-semibold transition disabled:opacity-50 cursor-pointer",
                                                                disabled: *busy.read(),
                                                                onclick: move |_| {
                                                                    let c = comm_app.clone();
                                                                    let r = req_app.clone();
                                                                    busy.set(true);
                                                                    spawn(async move {
                                                                        match approve_join_request(&c, &r).await {
                                                                            Ok(_) => {
                                                                                push_notice(UserNotice::General {
                                                                                    level: NoticeLevel::Success,
                                                                                    title: "Member approved".to_string(),
                                                                                    body: "Updated approved members list (kind 34551).".to_string(),
                                                                                });
                                                                                on_updated.call(());
                                                                            }
                                                                            Err(e) => push_notice(UserNotice::General {
                                                                                level: NoticeLevel::Error,
                                                                                title: "Approval failed".to_string(),
                                                                                body: e,
                                                                            }),
                                                                        }
                                                                        busy.set(false);
                                                                    });
                                                                },
                                                                CheckIcon { class: "w-3.5 h-3.5".to_string() }
                                                                "Approve"
                                                            }
                                                            button {
                                                                r#type: "button",
                                                                class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-lg bg-destructive/12 hover:bg-destructive/20 text-destructive text-xs font-semibold transition disabled:opacity-50 cursor-pointer",
                                                                disabled: *busy.read(),
                                                                onclick: move |_| {
                                                                    let c = comm_dec.clone();
                                                                    let pk = pk_dec.clone();
                                                                    busy.set(true);
                                                                    spawn(async move {
                                                                        match decline_join_request(&c, &pk, None).await {
                                                                            Ok(_) => {
                                                                                push_notice(UserNotice::General {
                                                                                    level: NoticeLevel::Info,
                                                                                    title: "Request declined".to_string(),
                                                                                    body: "Updated declined members list (kind 34552).".to_string(),
                                                                                });
                                                                                on_updated.call(());
                                                                            }
                                                                            Err(e) => push_notice(UserNotice::General {
                                                                                level: NoticeLevel::Error,
                                                                                title: "Decline failed".to_string(),
                                                                                body: e,
                                                                            }),
                                                                        }
                                                                        busy.set(false);
                                                                    });
                                                                },
                                                                XCircleIcon { class: "w-3.5 h-3.5".to_string() }
                                                                "Decline"
                                                            }
                                                        }
                                                    }
                                                }
                                                if let Some(ref reason) = req.reason
                                                    && !reason.trim().is_empty()
                                                {
                                                    p { class: "text-xs text-muted-foreground bg-muted/40 rounded-lg px-3 py-2 whitespace-pre-wrap",
                                                        "{reason}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    },

                    ModTab::Reports => rsx! {
                        if reports.is_empty() {
                            div { class: "py-10 text-center text-sm text-muted-foreground space-y-1",
                                FlagIcon { class: "w-8 h-8 text-muted-foreground mx-auto".to_string() }
                                p { class: "font-medium text-foreground", "No community reports" }
                                p { class: "text-xs", "NIP-56 kind 1984 reports targeting this community will appear here." }
                            }
                        } else {
                            div { class: "space-y-3",
                                for rep in reports.iter() {
                                    {
                                        let rep_id = rep.id.clone();
                                        let rep_note = close_reason_map
                                            .read()
                                            .get(&rep_id)
                                            .cloned()
                                            .unwrap_or_default();
                                        let ago = format_relative_time_or(rep.created_at, "just now");
                                        let comm_close = community.clone();
                                        let rep_for_close = rep.clone();
                                        let comm_ban = community.clone();
                                        let target_pk_opt = rep.target_pubkey.clone();
                                        let rep_id_input = rep.id.clone();
                                        rsx! {
                                            div {
                                                key: "rep-{rep.id}",
                                                class: if rep.is_closed() {
                                                    "p-3.5 rounded-xl border border-border/60 bg-muted/20 opacity-75 space-y-2"
                                                } else {
                                                    "p-3.5 rounded-xl border border-destructive/30 bg-background space-y-2.5"
                                                },
                                                div { class: "flex items-center justify-between gap-2 flex-wrap",
                                                    div { class: "flex items-center gap-1.5 flex-wrap",
                                                        span { class: "px-2 py-0.5 rounded-full bg-destructive/15 text-destructive text-[11px] font-semibold uppercase",
                                                            "{rep.report_type}"
                                                        }
                                                        if rep.is_closed() {
                                                            span { class: "px-2 py-0.5 rounded-full bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 text-[11px] font-semibold",
                                                                "Closed"
                                                            }
                                                        }
                                                        span { class: "text-xs text-muted-foreground",
                                                            "by {format_npub_short(&rep.reporter_pubkey)} · {ago}"
                                                        }
                                                    }
                                                    if let Some(ref target_eid) = rep.target_event_id {
                                                        Link {
                                                            to: crate::route_paths::community_post_detail(&(community.naddr.clone()), &(target_eid.clone())),
                                                            class: "inline-flex items-center gap-1 text-xs text-primary hover:underline",
                                                            ExternalLinkIcon { class: "w-3.5 h-3.5".to_string() }
                                                            "View Post"
                                                        }
                                                    }
                                                }
                                                if let Some(ref reason) = rep.reason {
                                                    p { class: "text-xs text-foreground/90 whitespace-pre-wrap",
                                                        "{reason}"
                                                    }
                                                }
                                                if let Some(ref close_note) = rep.close_reason {
                                                    p { class: "text-[11px] text-muted-foreground italic",
                                                        "Resolution note: {close_note}"
                                                    }
                                                }
                                                if !rep.is_closed() && has_signer {
                                                    div { class: "flex flex-col sm:flex-row gap-2 pt-1",
                                                        input {
                                                            r#type: "text",
                                                            class: "flex-1 px-3 py-1.5 rounded-lg border border-border bg-background text-xs focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                                            placeholder: "Resolution note (optional)…",
                                                            value: "{rep_note}",
                                                            oninput: move |e| {
                                                                close_reason_map
                                                                    .write()
                                                                    .insert(rep_id_input.clone(), e.value());
                                                            },
                                                        }
                                                        div { class: "flex items-center gap-1.5 shrink-0",
                                                            button {
                                                                r#type: "button",
                                                                class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-lg bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 disabled:opacity-50 cursor-pointer",
                                                                disabled: *busy.read(),
                                                                onclick: move |_| {
                                                                    let c = comm_close.clone();
                                                                    let r = rep_for_close.clone();
                                                                    let note = close_reason_map
                                                                        .peek()
                                                                        .get(&r.id)
                                                                        .cloned()
                                                                        .unwrap_or_default();
                                                                    busy.set(true);
                                                                    spawn(async move {
                                                                        let opt = (!note.trim().is_empty()).then_some(note.trim());
                                                                        match close_report(&c, &r, opt).await {
                                                                            Ok(_) => {
                                                                                push_notice(UserNotice::General {
                                                                                    level: NoticeLevel::Success,
                                                                                    title: "Report closed".to_string(),
                                                                                    body: "Published NIP-72 kind 4554 close report.".to_string(),
                                                                                });
                                                                                on_updated.call(());
                                                                            }
                                                                            Err(e) => push_notice(UserNotice::General {
                                                                                level: NoticeLevel::Error,
                                                                                title: "Failed to close report".to_string(),
                                                                                body: e,
                                                                            }),
                                                                        }
                                                                        busy.set(false);
                                                                    });
                                                                },
                                                                CheckIcon { class: "w-3.5 h-3.5".to_string() }
                                                                "Close Report"
                                                            }
                                                            if let Some(ref target_pk) = target_pk_opt {
                                                                {
                                                                    let pk_ban = target_pk.clone();
                                                                    rsx! {
                                                                        button {
                                                                            r#type: "button",
                                                                            class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-lg bg-destructive/12 hover:bg-destructive/20 text-destructive text-xs font-semibold disabled:opacity-50 cursor-pointer",
                                                                            disabled: *busy.read(),
                                                                            onclick: move |_| {
                                                                                let c = comm_ban.clone();
                                                                                let pk = pk_ban.clone();
                                                                                busy.set(true);
                                                                                spawn(async move {
                                                                                    match ban_member(&c, &pk, None).await {
                                                                                        Ok(_) => {
                                                                                            push_notice(UserNotice::General {
                                                                                                level: NoticeLevel::Warning,
                                                                                                title: "Author banned".to_string(),
                                                                                                body: "Added user to kind 34553 ban list.".to_string(),
                                                                                            });
                                                                                            on_updated.call(());
                                                                                        }
                                                                                        Err(e) => push_notice(UserNotice::General {
                                                                                            level: NoticeLevel::Error,
                                                                                            title: "Ban failed".to_string(),
                                                                                            body: e,
                                                                                        }),
                                                                                    }
                                                                                    busy.set(false);
                                                                                });
                                                                            },
                                                                            "Ban User"
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    },

                    ModTab::Members => {
                        let active_list: &Vec<String> = match cur_member_tab {
                            MemberListTab::Approved => &approved_members,
                            MemberListTab::Declined => &declined_members,
                            MemberListTab::Banned => &banned_members,
                        };
                        let action_placeholder = match cur_member_tab {
                            MemberListTab::Approved => "Add approved member (npub1… or hex)",
                            MemberListTab::Declined => "Add declined user (npub1… or hex)",
                            MemberListTab::Banned => "Ban user (npub1… or hex)",
                        };
                        rsx! {
                            div { class: "space-y-4",
                                div { class: "flex items-center gap-1.5",
                                    for (sub, label, count) in [
                                        (MemberListTab::Approved, "Approved (34551)", approved_members.len()),
                                        (MemberListTab::Declined, "Declined (34552)", declined_members.len()),
                                        (MemberListTab::Banned, "Banned (34553)", banned_members.len()),
                                    ] {
                                        button {
                                            key: "sub-{label}",
                                            r#type: "button",
                                            class: if cur_member_tab == sub {
                                                "px-3 py-1 rounded-lg bg-primary/15 text-primary text-xs font-semibold cursor-pointer"
                                            } else {
                                                "px-3 py-1 rounded-lg bg-muted/50 text-muted-foreground hover:text-foreground text-xs font-medium cursor-pointer"
                                            },
                                            onclick: move |_| {
                                                member_subtab.set(sub);
                                                member_error.set(None);
                                            },
                                            "{label} · {count}"
                                        }
                                    }
                                }

                                if has_signer {
                                    div { class: "space-y-1.5",
                                        div { class: "flex gap-2",
                                            input {
                                                r#type: "text",
                                                class: "flex-1 px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                                placeholder: "{action_placeholder}",
                                                value: "{member_input}",
                                                disabled: *busy.read(),
                                                oninput: move |e| member_input.set(e.value()),
                                            }
                                            button {
                                                r#type: "button",
                                                class: "inline-flex items-center gap-1 px-3.5 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 disabled:opacity-50 cursor-pointer shrink-0",
                                                disabled: *busy.read() || member_input.read().trim().is_empty(),
                                                onclick: handle_add_member,
                                                PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                                "Add"
                                            }
                                        }
                                        if let Some(ref err) = *member_error.read() {
                                            p { class: "text-xs text-destructive", "{err}" }
                                        }
                                    }
                                }

                                if active_list.is_empty() {
                                    p { class: "py-6 text-center text-xs text-muted-foreground",
                                        "No users in this list yet."
                                    }
                                } else {
                                    div { class: "divide-y divide-border/60 rounded-xl border border-border overflow-hidden",
                                        for pk in active_list.iter() {
                                            {
                                                let meta = get_profile_tracked(pk);
                                                let name = meta
                                                    .as_ref()
                                                    .and_then(profiles::display_name_or_name)
                                                    .unwrap_or_else(|| format_npub_short(pk));
                                                let pic = meta.as_ref().and_then(|m| m.picture.clone());
                                                let short = format_npub_short(pk);
                                                let pk_rm = pk.clone();
                                                let comm_rm = community.clone();
                                                let rm_label = match cur_member_tab {
                                                    MemberListTab::Approved => "Remove",
                                                    MemberListTab::Declined => "Clear",
                                                    MemberListTab::Banned => "Unban",
                                                };
                                                rsx! {
                                                    div {
                                                        key: "mem-{pk}",
                                                        class: "flex items-center justify-between gap-2 px-3 py-2.5 bg-background",
                                                        Link {
                                                            to: crate::route_paths::address(&(profile_route_id(pk))),
                                                            class: "flex items-center gap-2.5 min-w-0 hover:underline",
                                                            UserAvatar {
                                                                picture: pic,
                                                                name: name.clone(),
                                                                class: "w-8 h-8 rounded-full shrink-0".to_string(),
                                                            }
                                                            div { class: "min-w-0",
                                                                div { class: "text-xs font-semibold truncate", "{name}" }
                                                                div { class: "text-[11px] font-mono text-muted-foreground truncate", "{short}" }
                                                            }
                                                        }
                                                        if has_signer {
                                                            button {
                                                                r#type: "button",
                                                                class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg border border-border hover:bg-destructive/12 hover:text-destructive text-xs font-medium transition disabled:opacity-50 cursor-pointer shrink-0",
                                                                disabled: *busy.read(),
                                                                onclick: move |_| {
                                                                    let c = comm_rm.clone();
                                                                    let target = pk_rm.clone();
                                                                    busy.set(true);
                                                                    spawn(async move {
                                                                        let res = match cur_member_tab {
                                                                            MemberListTab::Approved => remove_approved_member(&c, &target).await,
                                                                            MemberListTab::Declined => remove_declined_member(&c, &target).await,
                                                                            MemberListTab::Banned => unban_member(&c, &target).await,
                                                                        };
                                                                        match res {
                                                                            Ok(_) => {
                                                                                push_notice(UserNotice::General {
                                                                                    level: NoticeLevel::Info,
                                                                                    title: "Member list updated".to_string(),
                                                                                    body: format!("Updated list for {}.", format_npub_short(&target)),
                                                                                });
                                                                                on_updated.call(());
                                                                            }
                                                                            Err(e) => member_error.set(Some(e)),
                                                                        }
                                                                        busy.set(false);
                                                                    });
                                                                },
                                                                TrashOutlineIcon { class: "w-3.5 h-3.5".to_string() }
                                                                "{rm_label}"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    },

                    ModTab::Settings => rsx! {
                        div { class: "space-y-4",
                            div { class: "p-4 rounded-xl border border-border bg-background flex items-center justify-between gap-3",
                                div { class: "space-y-1",
                                    div { class: "text-sm font-semibold flex items-center gap-1.5",
                                        SettingsIcon { class: "w-4 h-4 text-primary".to_string() }
                                        "Community Definition (Kind 34550)"
                                    }
                                    p { class: "text-xs text-muted-foreground",
                                        if is_owner {
                                            "Edit name, description, banner, icon, rules, categories, moderators, and NIP-72 relays."
                                        } else {
                                            "Only the community owner can re-publish the kind 34550 community definition."
                                        }
                                    }
                                }
                                if is_owner {
                                    Link {
                                        to: crate::route_paths::community_new((Some(community.naddr.clone())).as_deref()),
                                        class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:bg-primary/90 shrink-0",
                                        EditIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Edit Definition"
                                    }
                                }
                            }
                            div { class: "p-4 rounded-xl border border-border bg-muted/20 text-xs space-y-1.5",
                                div { class: "font-semibold text-foreground", "Coordinate" }
                                p { class: "font-mono text-muted-foreground break-all", "{community.a_tag}" }
                                div { class: "font-semibold text-foreground pt-2", "Configured Relays ({community.relays.len()})" }
                                if community.relays.is_empty() {
                                    p { class: "text-muted-foreground", "Using user default outbox & read relays." }
                                } else {
                                    for (i, rel) in community.relays.iter().enumerate() {
                                        p { key: "set-rel-{i}", class: "font-mono text-muted-foreground",
                                            "{rel.url}"
                                            if let Some(m) = rel.marker { " ({m.as_str()})" }
                                        }
                                    }
                                }
                            }
                        }
                    },
                }
            }
        }
    }
}
