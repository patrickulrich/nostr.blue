//! Dedicated Community Thread Detail Route (`/community/:naddr/post/:event_id`)
//!
//! Renders a focused community post alongside its full collapsible nested reply
//! tree, WoT-tiered reply collapsing (`group_outside_network_runs`), orphan reply
//! preservation, and inline NIP-22 reply composer.

use crate::components::icons::{
    AlertTriangleIcon, ArrowLeftIcon, ChevronDownIcon, ChevronRightIcon, RefreshIcon, ShieldIcon,
    UsersIcon,
};
use crate::components::{
    CommunityPostCard, CommunityPostCardSkeleton, CommunityPostComposerInline, ResilientImage,
};
use crate::hooks::use_stale_guard;
use crate::hooks::use_viewport_engagement::{
    spawn_coalesced_count_flush, use_viewport_engagement_observer,
};
use crate::routes::Route;
use crate::stores::community_store::{
    build_reply_tree_for_post, fetch_community_by_naddr, fetch_community_post_by_id,
    fetch_post_replies, get_cached_community_by_naddr, Community, CommunityPost, CommunityThread,
};
use crate::stores::nostr_client::{CLIENT_INITIALIZED, HAS_SIGNER};
use crate::stores::profiles::fetch_profiles_batch;
use crate::stores::social::wot_store::{self, TrustGroupedSegment};
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;
use nostr_sdk::prelude::{EventId, Kind};
use std::collections::HashSet;

#[component]
pub fn CommunityPostDetail(naddr: String, event_id: String) -> Element {
    let nav = navigator();
    let cached_comm = get_cached_community_by_naddr(&naddr);
    let mut community = use_signal(move || cached_comm.clone());
    let mut root_post = use_signal(|| Option::<CommunityPost>::None);
    let mut replies = use_signal(Vec::<CommunityPost>::new);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| Option::<String>::None);
    let refresh_nonce = use_stale_guard();
    let mut revealed_outside = use_signal(HashSet::<String>::new);
    let collapsed_branches = use_signal(HashSet::<String>::new);

    let load_guard = use_stale_guard();
    let client_ready = *CLIENT_INITIALIZED.read();
    let has_signer = *HAS_SIGNER.read();
    let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
    let relays_ready = !has_signer || relays_applied;

    let pending_counts: Signal<Vec<EventId>> = use_signal(Vec::new);
    let flush_nonce = use_stale_guard();
    let container_id = use_hook(|| format!("community-thread-{}", uuid::Uuid::new_v4()));
    let _observer =
        use_viewport_engagement_observer(Some(container_id.clone()), pending_counts, flush_nonce);
    let flush_track = flush_nonce.track();
    use_effect(use_reactive(&flush_track, move |nonce| {
        spawn_coalesced_count_flush(nonce, flush_nonce, pending_counts, 25);
    }));

    let naddr_eff = naddr.clone();
    let event_id_eff = event_id.clone();
    let nonce_val = refresh_nonce.track();
    use_effect(use_reactive(
        (&naddr_eff, &event_id_eff, &client_ready, &relays_ready, &nonce_val),
        move |(addr, eid, c_ready, r_ready, _nonce)| {
            if !c_ready || !r_ready {
                return;
            }
            let stamp = load_guard.bump();
            if root_post.peek().is_none() {
                loading.set(true);
            }
            error.set(None);
            spawn(async move {
                let comm = match fetch_community_by_naddr(&addr).await {
                    Ok(Some(c)) => c,
                    Ok(None) => {
                        if !load_guard.is_stale(stamp) {
                            error.set(Some("Community not found.".to_string()));
                            loading.set(false);
                        }
                        return;
                    }
                    Err(e) => {
                        if !load_guard.is_stale(stamp) {
                            error.set(Some(e));
                            loading.set(false);
                        }
                        return;
                    }
                };
                if load_guard.is_stale(stamp) {
                    return;
                }
                community.set(Some(comm.clone()));

                // Load moderation state (approvals, removals, deletions, bans, approved members)
                // BEFORE evaluating the direct-thread post and replies so removed/banned/unapproved
                // content cannot bypass community moderation on direct thread URLs.
                crate::stores::community_store::ensure_community_moderation_loaded(&comm, false)
                    .await;
                if load_guard.is_stale(stamp) {
                    return;
                }

                let (post_res, replies_res) = futures::join!(
                    fetch_community_post_by_id(&comm, &eid),
                    fetch_post_replies(&comm, &eid, 200),
                );
                if load_guard.is_stale(stamp) {
                    return;
                }

                let current_pk = crate::stores::auth_store::get_pubkey();
                let viewer_is_mod = current_pk
                    .as_deref()
                    .is_some_and(|pk| crate::stores::community_store::can_moderate(pk, &comm));

                let mut pubkeys = HashSet::new();
                match post_res {
                    Ok(Some(p)) => {
                        let is_own = current_pk
                            .as_deref()
                            .is_some_and(|me| me.eq_ignore_ascii_case(&p.pubkey));
                        match &p.approval_status {
                            crate::stores::community_store::ApprovalStatus::Removed(_)
                                if !viewer_is_mod =>
                            {
                                root_post.set(None);
                                error.set(Some(
                                    "This post has been removed by community moderators."
                                        .to_string(),
                                ));
                            }
                            crate::stores::community_store::ApprovalStatus::Pending
                                if !viewer_is_mod && !is_own =>
                            {
                                root_post.set(None);
                                error.set(Some(
                                    "This post is awaiting moderator approval.".to_string(),
                                ));
                            }
                            _ => {
                                pubkeys.insert(p.pubkey.clone());
                                root_post.set(Some(p));
                            }
                        }
                    }
                    Ok(None) => {
                        error.set(Some("Post not found in this community.".to_string()));
                    }
                    Err(e) => {
                        error.set(Some(e));
                    }
                }
                if let Ok(rep_list) = replies_res {
                    for r in &rep_list {
                        pubkeys.insert(r.pubkey.clone());
                    }
                    replies.set(rep_list);
                }
                if !pubkeys.is_empty() {
                    let batch: Vec<String> = pubkeys.into_iter().collect();
                    spawn(async move {
                        let _ = fetch_profiles_batch(batch).await;
                    });
                }
                loading.set(false);
            });
        },
    ));

    let comm_opt = community.read().clone();
    let root_opt = root_post.read().clone();
    let reply_list = replies.read().clone();

    let comm_name = comm_opt
        .as_ref()
        .map(|c| c.display_name().to_string())
        .unwrap_or_else(|| "Community Thread".to_string());
    let comm_img = comm_opt
        .as_ref()
        .and_then(|c| c.image.as_ref())
        .filter(|u| is_valid_http_url(u))
        .cloned();
    let back_naddr = naddr.clone();

    // Build nested reply tree rooted at `event_id` (orphan replies stay attached to root)
    let tree = build_reply_tree_for_post(&event_id, reply_list);

    // Group top-level reply branches with WoT-tiered collapsing (vouching owner, mods, and OP)
    let mut vouched: HashSet<String> = HashSet::new();
    if let Some(ref c) = comm_opt {
        vouched.insert(c.pubkey.to_ascii_lowercase());
        for m in &c.moderators {
            vouched.insert(m.to_ascii_lowercase());
        }
    }
    if let Some(ref p) = root_opt {
        vouched.insert(p.pubkey.to_ascii_lowercase());
    }
    let revealed_snap = revealed_outside.read().clone();
    let wot_active = wot_store::is_wot_active();
    let grouped_threads = wot_store::group_outside_network_runs(
        tree,
        wot_active,
        &revealed_snap,
        &vouched,
        |t: &CommunityThread| t.post.id.clone(),
        |t: &CommunityThread| t.post.pubkey.clone(),
        |t: &CommunityThread| Kind::from_u16(t.post.kind),
        |pk: &str| !wot_store::is_known_or_trusted(pk),
    );

    rsx! {
        div { class: "min-h-screen w-full",
            // Single 52px frosted header
            div { class: "sticky top-0 z-20 h-[52px] bg-background/85 backdrop-blur-md border-b border-border",
                div { class: "max-w-[780px] mx-auto h-full px-4 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        button {
                            r#type: "button",
                            aria_label: "Back to community",
                            class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer shrink-0",
                            onclick: move |_| {
                                nav.push(Route::CommunityPage {
                                    naddr: back_naddr.clone(),
                                });
                            },
                            ArrowLeftIcon { class: "w-5 h-5".to_string() }
                        }
                        div { class: "w-7 h-7 rounded-lg overflow-hidden bg-muted shrink-0 flex items-center justify-center",
                            if let Some(ref img) = comm_img {
                                ResilientImage {
                                    url: img.clone(),
                                    alt: comm_name.clone(),
                                    class: "w-full h-full object-cover".to_string(),
                                }
                            } else {
                                UsersIcon { class: "w-4 h-4 text-primary".to_string() }
                            }
                        }
                        div { class: "min-w-0",
                            h1 { class: "text-sm font-bold truncate leading-tight", "Thread" }
                            Link {
                                to: Route::CommunityPage { naddr: naddr.clone() },
                                class: "text-[11px] text-primary hover:underline truncate block leading-tight",
                                "{comm_name}"
                            }
                        }
                    }

                    button {
                        r#type: "button",
                        aria_label: "Refresh thread",
                        class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                        onclick: move |_| {
                            refresh_nonce.bump();
                        },
                        RefreshIcon { class: "w-4 h-4".to_string() }
                    }
                }
            }

            div {
                id: "{container_id}",
                class: "max-w-[780px] mx-auto px-4 py-5 space-y-5",

                if *loading.read() && root_opt.is_none() {
                    CommunityPostCardSkeleton {}
                    div { class: "space-y-3 pl-4",
                        CommunityPostCardSkeleton {}
                        CommunityPostCardSkeleton {}
                    }
                } else if let Some(ref err) = *error.read()
                    && root_opt.is_none()
                {
                    div { class: "rounded-2xl border border-destructive/30 bg-destructive/8 p-8 text-center space-y-3",
                        AlertTriangleIcon { class: "w-8 h-8 text-destructive mx-auto".to_string() }
                        p { class: "text-sm text-destructive", "{err}" }
                        Link {
                            to: Route::CommunityPage { naddr: naddr.clone() },
                            class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold",
                            "Back to {comm_name}"
                        }
                    }
                } else if let (Some(comm), Some(parent)) = (comm_opt, root_opt) {
                    // Root post
                    CommunityPostCard {
                        post: parent.clone(),
                        community: comm.clone(),
                        clickable: false,
                        on_reply_success: move |_| {
                            refresh_nonce.bump();
                        },
                        on_moderation_complete: move |_| {
                            refresh_nonce.bump();
                        },
                    }

                    // Inline reply composer
                    CommunityPostComposerInline {
                        community: comm.clone(),
                        reply_to: Some(parent.clone()),
                        on_success: move |_| {
                            refresh_nonce.bump();
                        },
                    }

                    // Replies header
                    div { class: "flex items-center justify-between pt-2",
                        h2 { class: "text-xs font-bold uppercase tracking-wider text-muted-foreground",
                            "Replies ({replies.read().len()})"
                        }
                    }

                    if grouped_threads.is_empty() {
                        div { class: "rounded-2xl border border-border/70 bg-card/60 p-8 text-center text-sm text-muted-foreground",
                            "No replies yet. Join the conversation above!"
                        }
                    } else {
                        div { class: "space-y-3",
                            for (seg_idx, segment) in grouped_threads.into_iter().enumerate() {
                                match segment {
                                    TrustGroupedSegment::Visible(branch) => rsx! {
                                        ThreadBranchView {
                                            key: "branch-{branch.post.id}",
                                            branch,
                                            community: comm.clone(),
                                            collapsed_branches,
                                            on_updated: move |_| {
                                                refresh_nonce.bump();
                                            },
                                        }
                                    },
                                    TrustGroupedSegment::CollapsedOutside(hidden_branches) => {
                                        let hidden_ids: Vec<String> = hidden_branches
                                            .iter()
                                            .map(|b| b.post.id.clone())
                                            .collect();
                                        let count = hidden_branches.len();
                                        rsx! {
                                            div {
                                                key: "wot-run-{seg_idx}",
                                                class: "flex items-center justify-between gap-2 px-3.5 py-2.5 rounded-xl border border-border/70 bg-muted/40 text-xs text-muted-foreground",
                                                div { class: "flex items-center gap-2",
                                                    ShieldIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                                    span {
                                                        if count == 1 {
                                                            "1 reply from outside your Web of Trust"
                                                        } else {
                                                            "{count} replies from outside your Web of Trust"
                                                        }
                                                    }
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "px-2.5 py-1 rounded-lg bg-background border border-border hover:bg-accent text-foreground font-medium transition cursor-pointer shrink-0",
                                                    onclick: move |_| {
                                                        let mut set = revealed_outside.write();
                                                        for id in &hidden_ids {
                                                            set.insert(id.clone());
                                                        }
                                                    },
                                                    "Show"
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

#[component]
fn ThreadBranchView(
    branch: CommunityThread,
    community: Community,
    mut collapsed_branches: Signal<HashSet<String>>,
    on_updated: EventHandler<()>,
) -> Element {
    let branch_id = branch.post.id.clone();
    let is_collapsed = collapsed_branches.read().contains(&branch_id);
    let reply_count = count_descendants(&branch.replies);

    rsx! {
        div { class: "space-y-2",
            CommunityPostCard {
                post: branch.post.clone(),
                community: community.clone(),
                depth: branch.depth,
                clickable: false,
                on_reply_success: move |_| on_updated.call(()),
                on_moderation_complete: move |_| on_updated.call(()),
            }

            if !branch.replies.is_empty() {
                div { class: "pl-3 sm:pl-5",
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1 text-[11px] font-medium text-muted-foreground hover:text-foreground mb-1.5 cursor-pointer",
                        onclick: move |_| {
                            let mut set = collapsed_branches.write();
                            if set.contains(&branch_id) {
                                set.remove(&branch_id);
                            } else {
                                set.insert(branch_id.clone());
                            }
                        },
                        if is_collapsed {
                            ChevronRightIcon { class: "w-3.5 h-3.5".to_string() }
                            "Show {reply_count} nested "
                            if reply_count == 1 { "reply" } else { "replies" }
                        } else {
                            ChevronDownIcon { class: "w-3.5 h-3.5".to_string() }
                            "Collapse thread ({reply_count})"
                        }
                    }

                    if !is_collapsed {
                        div { class: "space-y-2.5",
                            for child in branch.replies.into_iter() {
                                ThreadBranchView {
                                    key: "child-{child.post.id}",
                                    branch: child,
                                    community: community.clone(),
                                    collapsed_branches,
                                    on_updated,
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

fn count_descendants(replies: &[CommunityThread]) -> usize {
    replies
        .iter()
        .map(|r| 1 + count_descendants(&r.replies))
        .sum()
}
