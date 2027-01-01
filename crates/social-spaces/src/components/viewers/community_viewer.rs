//! Reddit-Style 2-Column NIP-72 Community Hub Viewer (`CommunityViewer`)
//!
//! Features:
//! - Single `52px` frosted top header (zero double-stacking)
//! - Desktop 2-column layout (`max-w-[1160px]`): left focused feed (`max-w-[740px]`) +
//!   right sticky sidebar (`w-[320px] scrollbar-minimal`) with About, Rules, NIP-9B
//!   rule summary, Owner & Moderators (`ProfileTrustBadge`/`ProfileTrustSheet`), and Relays
//! - Mobile Info `Sheet` (`.scrollbar-styled`)
//! - `Hot` / `New` / `Top` / `Zapped` sorting, `Approved` / `All`, `WotTogglePill`, in-community search
//! - Pinned Posts (`34554`) strip, live subscription `NewItemsNotice`, SWR refresh
//! - Pre-filter raw cursor pagination (`fetch_community_posts_page`), viewport engagement
//!   observer (`use_viewport_engagement_observer` + `spawn_coalesced_count_flush`)
//! - Community-scoped durable relays (`ensure_room_relays` / `cleanup_room_relays`)
//! - Inline `Mod Center (N)` view for Owner & Moderators

use nostrblue_protocol::CompactSortExt;
use crate::components::community::CommunityModCenter;
use crate::components::icons::{
    AlertTriangleIcon, ArrowLeftIcon, CloseIcon, CrownIcon, EditIcon, FlameIcon, InfoIcon, PinIcon,
    RefreshIcon, SearchIcon, ShieldIcon, SparklesIcon, TrendingUpIcon, UsersIcon, ZapIcon,
};
use crate::components::viewers::profile::trust_sheet::{ProfileTrustBadge, ProfileTrustSheet};
use crate::components::wot::WotTogglePill;
use crate::components::{
    CommunityPostCard, CommunityPostCardSkeleton, CommunityPostComposerInline, JoinButton,
    LoadMoreNotice, NewItemsNotice, PinCommunityButton, ResilientImage, RichContent, UserAvatar,
    UserRoleBadge,
};
use crate::hooks::use_viewport_engagement::{
    spawn_coalesced_count_flush, use_viewport_engagement_observer,
};
use crate::hooks::{
    get_global_interaction, use_infinite_scroll_with_generation, use_new_feed_items_for_list,
    use_stale_guard, use_windowed_list_scoped, LiveSubscriptionFilter, WindowConfig,
};
use crate::stores::auth_store;
use crate::stores::community_store::{
    self, can_moderate, compute_approval_status, fetch_approved_members, fetch_banned_members,
    fetch_community_by_naddr, fetch_community_join_requests, fetch_community_posts_page,
    fetch_community_reports, fetch_declined_members, fetch_pending_posts, fetch_pinned_posts,
    fetch_removed_posts, get_cached_community_by_naddr, get_membership_status, get_user_role,
    ApprovalStatus, Community, CommunityPost, APPROVED_MEMBERS_CACHE, COMMUNITY_REPORTS_CACHE,
    COMMUNITY_RULES_CACHE, PENDING_JOIN_REQUESTS_CACHE, PINNED_POSTS_CACHE,
    SUPPORTED_COMMUNITY_POST_KINDS,
};
use crate::stores::entity_store::EntityStoreExt;
use crate::stores::nostr_client::{CLIENT_INITIALIZED, HAS_SIGNER};
use crate::stores::profiles::{self, fetch_profiles_batch, get_profile_tracked};
use crate::stores::relay::room_relays::{
    cleanup_room_relays, ensure_room_relays, release_view_relays, retain_view_relays,
};
use crate::stores::social::wot_store;
use crate::utils::format::format_npub_short;
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;
use nostr_sdk::prelude::{EventId, Filter, Kind, SingleLetterTag};
use nostrblue_ui::{Sheet, SheetContent, SheetSide};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CommunityViewTab {
    Feed,
    ModCenter,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CommunitySort {
    Hot,
    New,
    Top,
    Zapped,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CommunityApprovalFilter {
    ApprovedOnly,
    All,
}

#[component]
pub fn CommunityViewer(naddr: String) -> Element {
    let nav = navigator();
    let cached_initial = get_cached_community_by_naddr(&naddr);
    let mut community = use_signal(move || cached_initial.clone());
    let mut loading_community = use_signal(move || community.peek().is_none());
    let mut error = use_signal(|| Option::<String>::None);

    let mut active_view = use_signal(|| CommunityViewTab::Feed);
    let mut sort_mode = use_signal(|| CommunitySort::Hot);
    let mut approval_filter = use_signal(|| CommunityApprovalFilter::ApprovedOnly);
    let mut wot_only = use_signal(|| false);
    let mut search_query = use_signal(String::new);
    let mut show_info_sheet = use_signal(|| false);
    let mut trust_sheet_target = use_signal(|| Option::<(String, String)>::None);
    let mut trust_sheet_open = use_signal(|| false);
    let empty_ore = use_signal(|| None);

    let mut posts = use_signal(Vec::<CommunityPost>::new);
    let mut pending_posts = use_signal(Vec::<CommunityPost>::new);
    let mut removed_posts = use_signal(Vec::<CommunityPost>::new);
    let mut moderation_rev = use_signal(|| 0u64);
    let mut loading_posts = use_signal(|| true);
    let mut refreshing = use_signal(|| false);
    let mut has_more = use_signal(|| true);
    let mut oldest_raw_ts = use_signal(|| Option::<u64>::None);
    let mut pagination_loading = use_signal(|| false);
    let mut pagination_error = use_signal(|| false);
    let mut settled = use_signal(|| false);
    let refresh_nonce = use_stale_guard();

    let comm_guard = use_stale_guard();
    let posts_guard = use_stale_guard();
    let feed_reset_guard = use_stale_guard();
    let list_generation = use_stale_guard();
    let mut added_relays = use_signal(Vec::<String>::new);
    let mut active_naddr_for_relays = use_signal(String::new);

    // Viewport engagement observer for O(1) reactive counts across ALL pages
    let pending_counts: Signal<Vec<EventId>> = use_signal(Vec::new);
    let flush_nonce = use_stale_guard();
    let container_id = use_hook(|| format!("community-feed-{}", uuid::Uuid::new_v4()));
    let _observer =
        use_viewport_engagement_observer(Some(container_id.clone()), pending_counts, flush_nonce);
    let flush_track = flush_nonce.track();
    use_effect(use_reactive(&flush_track, move |nonce| {
        spawn_coalesced_count_flush(nonce, flush_nonce, pending_counts, 25);
    }));

    // Clean up durable community relays on unmount (never scope-bound spawn in use_drop!)
    use_drop(move || {
        let urls = added_relays
            .try_write()
            .ok()
            .map(|mut w| std::mem::take(&mut *w))
            .unwrap_or_else(|| {
                added_relays
                    .try_peek()
                    .ok()
                    .map(|r| r.clone())
                    .unwrap_or_default()
            });
        if !urls.is_empty() {
            release_view_relays(&urls);
            crate::platform::spawn::spawn_forever_catch_unwind(
                "community_relay_cleanup",
                async move {
                    if let Some(client) = crate::stores::nostr_client::get_client() {
                        cleanup_room_relays(&client, &urls).await;
                    }
                },
            );
        }
    });

    let client_ready = *CLIENT_INITIALIZED.read();
    let has_signer = *HAS_SIGNER.read();
    let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
    let relays_ready = !has_signer || relays_applied;

    // Fetch community definition + membership/pinned/rules metadata + register community relays
    let naddr_for_load = naddr.clone();
    let nonce_val = refresh_nonce.track();
    use_effect(use_reactive(
        (&naddr_for_load, &client_ready, &relays_ready, &nonce_val),
        move |(addr, c_ready, r_ready, _nonce)| {
            if !c_ready || !r_ready {
                return;
            }
            let stamp = comm_guard.bump();
            if active_naddr_for_relays
                .try_peek()
                .ok()
                .is_none_or(|prev| prev.as_str() != addr.as_str())
            {
                active_naddr_for_relays.set(addr.clone());
                let prev_urls = added_relays
                    .try_write()
                    .ok()
                    .map(|mut w| std::mem::take(&mut *w))
                    .unwrap_or_default();
                if !prev_urls.is_empty() {
                    release_view_relays(&prev_urls);
                    crate::platform::spawn::spawn_forever_catch_unwind(
                        "community_relay_switch_cleanup",
                        async move {
                            if let Some(client) = crate::stores::nostr_client::get_client() {
                                cleanup_room_relays(&client, &prev_urls).await;
                            }
                        },
                    );
                }
            }
            if let Some(cached) = get_cached_community_by_naddr(&addr) {
                community.set(Some(cached));
                loading_community.set(false);
            } else {
                loading_community.set(true);
            }
            error.set(None);
            spawn(async move {
                match fetch_community_by_naddr(&addr).await {
                    Ok(Some(comm)) => {
                        if comm_guard.is_stale(stamp) {
                            return;
                        }
                        // Ensure community-advertised relays are durable pool members
                        let relay_urls = comm.all_relay_urls();
                        if !relay_urls.is_empty()
                            && let Some(client) = crate::stores::nostr_client::get_client()
                        {
                            let membership = ensure_room_relays(&client, &relay_urls).await;
                            if !membership.newly_added.is_empty() {
                                if comm_guard.is_stale(stamp)
                                    || dioxus::core::Runtime::try_current().is_none()
                                {
                                    cleanup_room_relays(&client, &membership.newly_added).await;
                                    return;
                                }
                                let Ok(mut tracked) = added_relays.try_write() else {
                                    cleanup_room_relays(&client, &membership.newly_added).await;
                                    return;
                                };
                                let mut newly_tracked = Vec::new();
                                for url in membership.newly_added {
                                    if !tracked.contains(&url) {
                                        tracked.push(url.clone());
                                        newly_tracked.push(url);
                                    }
                                }
                                drop(tracked);
                                if !newly_tracked.is_empty() {
                                    retain_view_relays(&newly_tracked);
                                }
                            }
                        }
                        if comm_guard.is_stale(stamp) {
                            return;
                        }

                        // Preload owner + moderator profiles in one batch
                        let mut mod_pks = vec![comm.pubkey.clone()];
                        mod_pks.extend(comm.moderators.clone());
                        spawn(async move {
                            let _ = fetch_profiles_batch(mod_pks).await;
                        });

                        // Load members, declined, banned, and pinned posts in parallel
                        let c_meta = comm.clone();
                        let current_pk = auth_store::get_pubkey();
                        let is_mod = current_pk
                            .as_deref()
                            .is_some_and(|pk| can_moderate(pk, &c_meta));

                        community.set(Some(comm));
                        loading_community.set(false);

                        let (_, _, _, _) = futures::join!(
                            fetch_approved_members(&c_meta),
                            fetch_declined_members(&c_meta),
                            fetch_banned_members(&c_meta),
                            fetch_pinned_posts(&c_meta),
                        );
                        if !comm_guard.is_stale(stamp) {
                            let next_rev = moderation_rev.peek().wrapping_add(1);
                            moderation_rev.set(next_rev);
                        }

                        // Preload Mod Center queues if current user is Owner/Moderator
                        if is_mod && !comm_guard.is_stale(stamp) {
                            let (pend_res, rem_res, _, _) = futures::join!(
                                fetch_pending_posts(&c_meta),
                                fetch_removed_posts(&c_meta),
                                fetch_community_join_requests(&c_meta),
                                fetch_community_reports(&c_meta),
                            );
                            if !comm_guard.is_stale(stamp) {
                                if let Ok(pend) = pend_res {
                                    pending_posts.set(pend);
                                }
                                if let Ok(rem) = rem_res {
                                    removed_posts.set(rem);
                                }
                                let next_rev = moderation_rev.peek().wrapping_add(1);
                                moderation_rev.set(next_rev);
                            }
                        }
                    }
                    Ok(None) => {
                        if !comm_guard.is_stale(stamp) {
                            error.set(Some("Community not found on connected relays.".to_string()));
                            loading_community.set(false);
                        }
                    }
                    Err(e) => {
                        if !comm_guard.is_stale(stamp) {
                            error.set(Some(e));
                            loading_community.set(false);
                        }
                    }
                }
            });
        },
    ));

    // Fetch initial posts whenever community, approval filter, or refresh_nonce changes
    let comm_a_tag = community.read().as_ref().map(|c| c.a_tag.clone());
    let filter_mode = *approval_filter.read();
    use_effect(use_reactive(
        (&comm_a_tag, &filter_mode, &nonce_val),
        move |(a_tag_opt, mode, _nonce)| {
            let Some(_a_tag) = a_tag_opt else {
                return;
            };
            let Some(comm) = community.peek().clone() else {
                return;
            };
            let stamp = posts_guard.bump();
            let first = posts.peek().is_empty();
            if first {
                loading_posts.set(true);
            }
            let include_pending = mode == CommunityApprovalFilter::All;
            let session_gen = auth_store::session_generation();
            spawn(async move {
                match fetch_community_posts_page(&comm, 60, include_pending, None, true).await {
                    Ok(page) => {
                        if posts_guard.is_stale(stamp) {
                            return;
                        }
                        let author_pks: Vec<String> = page
                            .posts
                            .iter()
                            .map(|p| p.pubkey.clone())
                            .collect::<HashSet<_>>()
                            .into_iter()
                            .collect();
                        if !author_pks.is_empty() {
                            spawn(async move {
                                let _ = fetch_profiles_batch(author_pks).await;
                            });
                        }
                        let top_ids: Vec<EventId> = page
                            .posts
                            .iter()
                            .filter(|p| p.is_top_level)
                            .filter_map(|p| EventId::parse(&p.id).ok())
                            .take(50)
                            .collect();
                        if !top_ids.is_empty() {
                            spawn(hydrate_community_post_counts(top_ids, session_gen));
                        }
                        oldest_raw_ts.set(page.oldest_raw_ts);
                        has_more.set(page.has_more);
                        posts.set(page.posts);
                        let next_rev = moderation_rev.peek().wrapping_add(1);
                        moderation_rev.set(next_rev);
                        settled.set(true);
                        list_generation.bump();
                        feed_reset_guard.bump();
                    }
                    Err(e) => {
                        log::warn!("Failed to fetch community posts: {e}");
                    }
                }
                if !posts_guard.is_stale(stamp) {
                    loading_posts.set(false);
                    refreshing.set(false);
                }
            });
        },
    ));

    // Live subscription for new community posts (`A`)
    let live_a_tag = comm_a_tag.clone().unwrap_or_default();
    let live_filter = if live_a_tag.is_empty() {
        None
    } else {
        let kinds: Vec<Kind> = SUPPORTED_COMMUNITY_POST_KINDS
            .iter()
            .map(|&k| Kind::from_u16(k))
            .collect();
        Some(LiveSubscriptionFilter::Global(
            Filter::new()
                .kinds(kinds)
                .custom_tag(SingleLetterTag::UPPERCASE_A, &live_a_tag)
                .limit(20),
        ))
    };
    let refresh_cb = use_callback(move |_: ()| {
        refresh_nonce.bump();
    });
    let new_items = use_new_feed_items_for_list(
        ReadSignal::from(posts),
        ReadSignal::from(settled),
        list_generation,
        refresh_cb,
        live_filter,
        live_a_tag.clone(),
        |p: &CommunityPost| p.id.clone(),
        |ev: &nostr::event::Event| ev.id.to_hex(),
        move |ev: &nostr::event::Event| SUPPORTED_COMMUNITY_POST_KINDS.contains(&ev.kind.as_u16()),
    );

    // Infinite scroll load_more using pre-filter raw cursor (`oldest_raw_ts`)
    let load_more_cb = use_callback(move |_: ()| {
        if *pagination_loading.peek() || !*has_more.peek() {
            return;
        }
        let Some(comm) = community.peek().clone() else {
            return;
        };
        let Some(until_ts) = (*oldest_raw_ts.peek()).map(|ts| ts.saturating_sub(1)) else {
            has_more.set(false);
            return;
        };
        let include_pending = *approval_filter.peek() == CommunityApprovalFilter::All;
        let session_gen = auth_store::session_generation();
        pagination_loading.set(true);
        pagination_error.set(false);
        spawn(async move {
            match fetch_community_posts_page(&comm, 60, include_pending, Some(until_ts), false)
                .await
            {
                Ok(page) => {
                    if page.raw_count == 0 {
                        has_more.set(false);
                    } else {
                        let existing_ids: HashSet<String> =
                            posts.peek().iter().map(|p| p.id.clone()).collect();
                        let fresh: Vec<CommunityPost> = page
                            .posts
                            .into_iter()
                            .filter(|p| !existing_ids.contains(&p.id))
                            .collect();
                        let author_pks: Vec<String> = fresh
                            .iter()
                            .map(|p| p.pubkey.clone())
                            .collect::<HashSet<_>>()
                            .into_iter()
                            .collect();
                        if !author_pks.is_empty() {
                            spawn(async move {
                                let _ = fetch_profiles_batch(author_pks).await;
                            });
                        }
                        let fresh_top_ids: Vec<EventId> = fresh
                            .iter()
                            .filter(|p| p.is_top_level)
                            .filter_map(|p| EventId::parse(&p.id).ok())
                            .take(50)
                            .collect();
                        if !fresh_top_ids.is_empty() {
                            spawn(hydrate_community_post_counts(fresh_top_ids, session_gen));
                        }
                        if !fresh.is_empty() {
                            posts.write().extend(fresh);
                        }
                        if let Some(next_ts) = page.oldest_raw_ts {
                            oldest_raw_ts.set(Some(next_ts));
                        }
                        has_more.set(page.has_more);
                    }
                }
                Err(e) => {
                    log::warn!("Community load_more failed: {e}");
                    pagination_error.set(true);
                }
            }
            pagination_loading.set(false);
        });
    });

    let sentinel_id = use_infinite_scroll_with_generation(
        move || load_more_cb.call(()),
        has_more,
        pagination_loading,
        feed_reset_guard,
    );

    if *loading_community.read() && community.read().is_none() {
        return rsx! {
            div { class: "max-w-[1160px] mx-auto px-4 py-6 space-y-4",
                div { class: "h-40 rounded-2xl bg-muted/60 animate-pulse" }
                div { class: "grid grid-cols-1 lg:grid-cols-[1fr_320px] gap-6",
                    div { class: "space-y-3",
                        for idx in 0..4 {
                            CommunityPostCardSkeleton { key: "comm-skel-{idx}" }
                        }
                    }
                    div { class: "hidden lg:block h-80 rounded-2xl bg-muted/60 animate-pulse" }
                }
            }
        };
    }

    let Some(comm) = community.read().clone() else {
        return rsx! {
            div { class: "max-w-lg mx-auto px-4 py-12 text-center space-y-4",
                AlertTriangleIcon { class: "w-10 h-10 text-destructive mx-auto".to_string() }
                h2 { class: "text-lg font-bold", "Community Unavailable" }
                p { class: "text-sm text-muted-foreground",
                    "{error.read().clone().unwrap_or_else(|| \"Could not find this community.\".to_string())}"
                }
                Link {
                    to: crate::route_paths::communities(),
                    class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl bg-primary text-primary-foreground text-sm font-semibold",
                    ArrowLeftIcon { class: "w-4 h-4".to_string() }
                    "Back to Communities"
                }
            }
        };
    };

    let current_pk = auth_store::get_pubkey();
    let is_owner = current_pk
        .as_deref()
        .is_some_and(|pk| comm.pubkey.eq_ignore_ascii_case(pk));
    let is_mod = current_pk
        .as_deref()
        .is_some_and(|pk| can_moderate(pk, &comm));
    let membership_status = current_pk
        .as_deref()
        .map(|pk| get_membership_status(pk, &comm))
        .unwrap_or(community_store::MembershipStatus::None);
    let user_role = current_pk
        .as_deref()
        .map(|pk| get_user_role(pk, &comm))
        .unwrap_or(community_store::UserRole::Visitor);

    let approved_member_count = APPROVED_MEMBERS_CACHE
        .resolve()
        .get_tracked(&comm.a_tag)
        .map(|s| s.len())
        .unwrap_or(0);
    let pinned_ids: Vec<String> = PINNED_POSTS_CACHE
        .resolve()
        .get_tracked(&comm.a_tag)
        .unwrap_or_default();
    let pinned_set: HashSet<String> = pinned_ids.iter().cloned().collect();
    let structured_rules = COMMUNITY_RULES_CACHE.resolve().get_tracked(&comm.a_tag);

    let mod_pending_posts_count = pending_posts.read().len();
    let mod_join_req_count = PENDING_JOIN_REQUESTS_CACHE
        .resolve()
        .get_tracked(&comm.a_tag)
        .map(|v| v.len())
        .unwrap_or(0);
    let mod_open_reports_count = COMMUNITY_REPORTS_CACHE
        .resolve()
        .get_tracked(&comm.a_tag)
        .map(|v| v.iter().filter(|r| !r.is_closed()).count())
        .unwrap_or(0);
    let total_mod_badge = mod_pending_posts_count + mod_join_req_count + mod_open_reports_count;

    // Derive visible top-level posts (recomputing approval status reactively from current
    // moderation caches, hiding Removed posts even in "All posts", sorting, search, and WoT filter)
    let _mod_rev = *moderation_rev.read();
    let now_secs = crate::platform::timestamp::now_secs();
    let all_loaded: Vec<CommunityPost> = posts
        .read()
        .iter()
        .cloned()
        .map(|mut p| {
            p.approval_status = compute_approval_status(&p, &comm);
            p
        })
        .collect();
    let mut reply_counts_local: HashMap<String, usize> = HashMap::new();
    for p in &all_loaded {
        if !matches!(p.approval_status, ApprovalStatus::Removed(_))
            && let Some(ref pid) = p.parent_id
        {
            *reply_counts_local.entry(pid.clone()).or_insert(0) += 1;
        }
    }

    let q_lower = search_query.read().trim().to_ascii_lowercase();
    let is_wot = *wot_only.read();
    let cur_sort = *sort_mode.read();

    let mut top_level_posts: Vec<CommunityPost> = all_loaded
        .into_iter()
        .filter(|p| p.is_top_level)
        .filter(|p| match p.approval_status {
            ApprovalStatus::Removed(_) => false,
            ApprovalStatus::Pending => filter_mode == CommunityApprovalFilter::All,
            ApprovalStatus::Approved(_) | ApprovalStatus::AutoApproved(_) => true,
        })
        .filter(|p| {
            if !q_lower.is_empty() {
                let hit = p.content.to_ascii_lowercase().contains(&q_lower)
                    || p.title
                        .as_deref()
                        .is_some_and(|t| t.to_ascii_lowercase().contains(&q_lower));
                if !hit {
                    return false;
                }
            }
            !(is_wot
                && wot_store::is_wot_active()
                && !can_moderate(&p.pubkey, &comm)
                && !wot_store::is_known_or_trusted(&p.pubkey))
        })
        .collect();

    // Sort according to Hot / New / Top / Zapped
    top_level_posts.sort_compact_by(|a, b| match cur_sort {
        CommunitySort::New => b.created_at.cmp(&a.created_at),
        CommunitySort::Top => {
            let ca = get_global_interaction(&a.id);
            let cb = get_global_interaction(&b.id);
            let sa = ca.as_ref().map(|c| c.likes + c.replies * 2).unwrap_or(0)
                + reply_counts_local.get(&a.id).copied().unwrap_or(0) * 2;
            let sb = cb.as_ref().map(|c| c.likes + c.replies * 2).unwrap_or(0)
                + reply_counts_local.get(&b.id).copied().unwrap_or(0) * 2;
            sb.cmp(&sa).then_with(|| b.created_at.cmp(&a.created_at))
        }
        CommunitySort::Zapped => {
            let za = get_global_interaction(&a.id)
                .map(|c| c.zap_amount_sats)
                .unwrap_or(0);
            let zb = get_global_interaction(&b.id)
                .map(|c| c.zap_amount_sats)
                .unwrap_or(0);
            zb.cmp(&za).then_with(|| b.created_at.cmp(&a.created_at))
        }
        CommunitySort::Hot => {
            let score = |p: &CommunityPost| -> f64 {
                let c = get_global_interaction(&p.id);
                let likes = c.as_ref().map(|x| x.likes).unwrap_or(0) as f64;
                let replies = (c.as_ref().map(|x| x.replies).unwrap_or(0)
                    + reply_counts_local.get(&p.id).copied().unwrap_or(0))
                    as f64;
                let zaps = c.as_ref().map(|x| x.zap_amount_sats).unwrap_or(0) as f64;
                let engagement = 1.0 + likes + replies * 2.0 + (zaps / 21.0).sqrt();
                let age_hours = now_secs.saturating_sub(p.created_at) as f64 / 3600.0;
                engagement / (age_hours + 2.0).powf(1.3)
            };
            score(b)
                .partial_cmp(&score(a))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.created_at.cmp(&a.created_at))
        }
    });

    // Separate pinned posts (preserving 34554 order) from regular feed posts
    let mut pinned_posts_list: Vec<CommunityPost> = Vec::new();
    let mut regular_posts: Vec<CommunityPost> = Vec::new();
    if !pinned_ids.is_empty() && q_lower.is_empty() {
        let mut by_id: HashMap<String, CommunityPost> = HashMap::new();
        for p in top_level_posts {
            if pinned_set.contains(&p.id) {
                by_id.insert(p.id.clone(), p);
            } else {
                regular_posts.push(p);
            }
        }
        for pid in &pinned_ids {
            if let Some(p) = by_id.remove(pid) {
                pinned_posts_list.push(p);
            }
        }
    } else {
        regular_posts = top_level_posts;
    }

    let display_name = comm.display_name().to_string();
    let banner_url = comm
        .banner
        .as_ref()
        .filter(|u| is_valid_http_url(u))
        .cloned();
    let image_url = comm
        .image
        .as_ref()
        .filter(|u| is_valid_http_url(u))
        .cloned();

    // Shared sidebar content renderer (reused in sticky desktop right rail + mobile Info Sheet)
    let render_sidebar_cards = {
        let comm = comm.clone();
        let structured_rules = structured_rules.clone();
        let current_pk = current_pk.clone();
        move || {
            let owner_meta = get_profile_tracked(&comm.pubkey);
            let owner_name = owner_meta
                .as_ref()
                .and_then(profiles::display_name_or_name)
                .unwrap_or_else(|| format_npub_short(&comm.pubkey));
            let owner_pic = owner_meta.as_ref().and_then(|m| m.picture.clone());
            let owner_is_self = current_pk
                .as_deref()
                .is_some_and(|pk| pk.eq_ignore_ascii_case(&comm.pubkey));
            let owner_pk_sheet = comm.pubkey.clone();
            let owner_name_sheet = owner_name.clone();

            rsx! {
                // About card
                section { class: "rounded-2xl border border-border bg-card p-4 space-y-3",
                    h3 { class: "text-xs font-bold uppercase tracking-wider text-muted-foreground",
                        "About Community"
                    }
                    if let Some(ref desc) = comm.description
                        && !desc.trim().is_empty()
                    {
                        p { class: "text-sm text-foreground/90 whitespace-pre-wrap leading-relaxed",
                            "{desc}"
                        }
                    } else {
                        p { class: "text-xs text-muted-foreground italic",
                            "No community description provided."
                        }
                    }
                    div { class: "grid grid-cols-2 gap-2 pt-2 border-t border-border/70 text-center",
                        div { class: "p-2 rounded-xl bg-muted/40",
                            div { class: "text-base font-bold", "{approved_member_count}" }
                            div { class: "text-[11px] text-muted-foreground", "Approved" }
                        }
                        div { class: "p-2 rounded-xl bg-muted/40",
                            div { class: "text-base font-bold", "{comm.moderators.len() + 1}" }
                            div { class: "text-[11px] text-muted-foreground", "Moderators" }
                        }
                    }
                    if !comm.categories.is_empty() {
                        div { class: "flex items-center gap-1.5 flex-wrap pt-1",
                            for tag in comm.categories.iter() {
                                span {
                                    key: "side-cat-{tag}",
                                    class: "px-2 py-0.5 rounded-full bg-muted text-muted-foreground text-[11px] font-medium",
                                    "#{tag}"
                                }
                            }
                        }
                    }
                }

                // Rules + NIP-9B structured rule summary
                if comm.rules.as_deref().is_some_and(|r| !r.trim().is_empty())
                    || structured_rules.is_some()
                {
                    section { class: "rounded-2xl border border-border bg-card p-4 space-y-3",
                        h3 { class: "text-xs font-bold uppercase tracking-wider text-muted-foreground",
                            "Community Rules"
                        }
                        if let Some(ref rules_text) = comm.rules
                            && !rules_text.trim().is_empty()
                        {
                            div { class: "text-sm leading-relaxed",
                                RichContent {
                                    content: rules_text.clone(),
                                    tags: Vec::new(),
                                }
                            }
                        }
                        if let Some(ref sr) = structured_rules {
                            div { class: "p-2.5 rounded-xl bg-primary/8 border border-primary/20 text-xs space-y-1",
                                div { class: "font-semibold text-primary", "Structured Rules (NIP-9B)" }
                                if !sr.allowed_kinds.is_empty() {
                                    p { class: "text-muted-foreground",
                                        "Allowed kinds: {sr.allowed_kinds.iter().map(|k| k.to_string()).collect::<Vec<_>>().join(\", \")}"
                                    }
                                }
                                if let Some(max_b) = sr.max_event_size {
                                    p { class: "text-muted-foreground", "Max post size: {max_b} bytes" }
                                }
                                if let Some(depth) = sr.wot_min_depth {
                                    p { class: "text-muted-foreground", "WoT depth requirement: {depth}" }
                                }
                            }
                        }
                    }
                }

                // Owner & Moderators
                section { class: "rounded-2xl border border-border bg-card p-4 space-y-3",
                    h3 { class: "text-xs font-bold uppercase tracking-wider text-muted-foreground",
                        "Owner & Moderators"
                    }
                    div { class: "space-y-2.5",
                        // Owner row
                        div { class: "flex items-center justify-between gap-2",
                            Link {
                                to: crate::route_paths::address(&(crate::utils::nips::nip19_urls::profile_route_id(&comm.pubkey))),
                                class: "flex items-center gap-2 min-w-0 hover:underline",
                                UserAvatar {
                                    picture: owner_pic,
                                    name: owner_name.clone(),
                                    class: "w-7 h-7 rounded-full shrink-0".to_string(),
                                }
                                div { class: "min-w-0",
                                    div { class: "text-xs font-semibold truncate flex items-center gap-1",
                                        "{owner_name}"
                                        CrownIcon { class: "w-3 h-3 text-violet-500 shrink-0".to_string() }
                                    }
                                    div { class: "text-[10px] text-muted-foreground", "Owner" }
                                }
                            }
                            ProfileTrustBadge {
                                pubkey_hex: comm.pubkey.clone(),
                                is_own_profile: owner_is_self,
                                on_open_sheet: move |_| {
                                    trust_sheet_target.set(Some((
                                        owner_pk_sheet.clone(),
                                        owner_name_sheet.clone(),
                                    )));
                                    trust_sheet_open.set(true);
                                },
                            }
                        }

                        // Additional moderators
                        for mod_pk in comm.moderators.iter() {
                            {
                                let meta = get_profile_tracked(mod_pk);
                                let m_name = meta
                                    .as_ref()
                                    .and_then(profiles::display_name_or_name)
                                    .unwrap_or_else(|| format_npub_short(mod_pk));
                                let m_pic = meta.as_ref().and_then(|m| m.picture.clone());
                                let m_self = current_pk
                                    .as_deref()
                                    .is_some_and(|pk| pk.eq_ignore_ascii_case(mod_pk));
                                let m_pk_sheet = mod_pk.clone();
                                let m_name_sheet = m_name.clone();
                                rsx! {
                                    div {
                                        key: "mod-row-{mod_pk}",
                                        class: "flex items-center justify-between gap-2",
                                        Link {
                                            to: crate::route_paths::address(&(crate::utils::nips::nip19_urls::profile_route_id(mod_pk))),
                                            class: "flex items-center gap-2 min-w-0 hover:underline",
                                            UserAvatar {
                                                picture: m_pic,
                                                name: m_name.clone(),
                                                class: "w-7 h-7 rounded-full shrink-0".to_string(),
                                            }
                                            div { class: "min-w-0",
                                                div { class: "text-xs font-semibold truncate flex items-center gap-1",
                                                    "{m_name}"
                                                    ShieldIcon { class: "w-3 h-3 text-primary shrink-0".to_string() }
                                                }
                                                div { class: "text-[10px] text-muted-foreground", "Moderator" }
                                            }
                                        }
                                        ProfileTrustBadge {
                                            pubkey_hex: mod_pk.clone(),
                                            is_own_profile: m_self,
                                            on_open_sheet: move |_| {
                                                trust_sheet_target.set(Some((
                                                    m_pk_sheet.clone(),
                                                    m_name_sheet.clone(),
                                                )));
                                                trust_sheet_open.set(true);
                                            },
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Community Relays
                if !comm.relays.is_empty() {
                    section { class: "rounded-2xl border border-border bg-card p-4 space-y-2.5",
                        h3 { class: "text-xs font-bold uppercase tracking-wider text-muted-foreground",
                            "Community Relays"
                        }
                        div { class: "space-y-1.5",
                            for (idx, rel) in comm.relays.iter().enumerate() {
                                div {
                                    key: "side-rel-{idx}",
                                    class: "flex items-center justify-between gap-2 text-xs",
                                    span { class: "font-mono text-muted-foreground truncate",
                                        "{rel.url}"
                                    }
                                    if let Some(m) = rel.marker {
                                        span { class: "px-1.5 py-0.5 rounded bg-muted text-muted-foreground text-[10px] shrink-0",
                                            "{m.as_str()}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    };

    let trigger_refresh = move |_| {
        refreshing.set(true);
        refresh_nonce.bump();
    };

    rsx! {
        div { class: "min-h-screen w-full",
            // Single 52px frosted top header (zero double-stacking)
            div { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border pt-safe-top lg:pt-0",
                div { class: "max-w-[1160px] mx-auto h-[52px] px-4 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2 min-w-0",
                        button {
                            r#type: "button",
                            aria_label: "Back to communities",
                            class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer shrink-0",
                            onclick: move |_| {
                                nav.push(crate::route_paths::communities());
                            },
                            ArrowLeftIcon { class: "w-5 h-5".to_string() }
                        }
                        div { class: "w-7 h-7 rounded-lg overflow-hidden bg-muted shrink-0 flex items-center justify-center",
                            if let Some(ref img) = image_url {
                                ResilientImage {
                                    url: img.clone(),
                                    alt: display_name.clone(),
                                    class: "w-full h-full object-cover".to_string(),
                                }
                            } else {
                                UsersIcon { class: "w-4 h-4 text-primary".to_string() }
                            }
                        }
                        div { class: "min-w-0",
                            h1 { class: "text-sm font-bold truncate leading-tight", "{display_name}" }
                            p { class: "text-[11px] font-mono text-muted-foreground truncate leading-tight",
                                "n/{comm.d_tag}"
                            }
                        }
                    }

                    div { class: "flex items-center gap-1.5 shrink-0",
                        if is_mod {
                            button {
                                r#type: "button",
                                class: if *active_view.read() == CommunityViewTab::ModCenter {
                                    "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-primary text-primary-foreground text-xs font-semibold transition cursor-pointer"
                                } else {
                                    "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full bg-muted/70 hover:bg-accent text-foreground text-xs font-medium transition cursor-pointer"
                                },
                                onclick: move |_| {
                                    let cur = *active_view.peek();
                                    active_view.set(if cur == CommunityViewTab::ModCenter {
                                        CommunityViewTab::Feed
                                    } else {
                                        CommunityViewTab::ModCenter
                                    });
                                },
                                ShieldIcon { class: "w-3.5 h-3.5".to_string() }
                                span { class: "hidden sm:inline", "Mod Center" }
                                if total_mod_badge > 0 {
                                    span { class: "px-1.5 py-0.2 rounded-full bg-destructive text-destructive-foreground text-[10px] font-bold",
                                        "{total_mod_badge}"
                                    }
                                }
                            }
                        }
                        PinCommunityButton { a_tag: comm.a_tag.clone() }
                        button {
                            r#type: "button",
                            aria_label: "Community info",
                            title: "Community info & rules",
                            class: "lg:hidden p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                            onclick: move |_| show_info_sheet.set(true),
                            InfoIcon { class: "w-4 h-4".to_string() }
                        }
                        button {
                            r#type: "button",
                            aria_label: "{tr(\"common.refresh\")}",
                            class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                            disabled: *refreshing.read(),
                            onclick: trigger_refresh,
                            RefreshIcon {
                                class: if *refreshing.read() {
                                    "w-4 h-4 animate-spin".to_string()
                                } else {
                                    "w-4 h-4".to_string()
                                },
                            }
                        }
                    }
                }
            }

            // Hero banner + identity card + 2-column desktop hub
            div { class: "max-w-[1160px] mx-auto px-4 py-4 space-y-5",
                // Hero card
                div { class: "rounded-2xl border border-border bg-card overflow-hidden",
                    div { class: "relative h-28 sm:h-36 w-full bg-muted/60 overflow-hidden",
                        if let Some(ref banner) = banner_url {
                            ResilientImage {
                                url: banner.clone(),
                                alt: format!("{display_name} banner"),
                                class: "w-full h-full object-cover".to_string(),
                            }
                            div { class: "absolute inset-0 bg-gradient-to-t from-black/55 via-transparent to-transparent" }
                        } else {
                            div { class: "w-full h-full bg-gradient-to-r from-primary/20 via-violet-500/15 to-muted/40" }
                        }
                    }
                    div { class: "px-4 sm:px-5 pb-4 pt-0 flex flex-col sm:flex-row sm:items-end justify-between gap-3",
                        div { class: "flex items-end gap-3.5 -mt-8 relative z-10 min-w-0",
                            div { class: "w-16 h-16 sm:w-20 sm:h-20 rounded-2xl border-4 border-card bg-card shadow-sm overflow-hidden shrink-0 flex items-center justify-center",
                                if let Some(ref img) = image_url {
                                    ResilientImage {
                                        url: img.clone(),
                                        alt: display_name.clone(),
                                        class: "w-full h-full object-cover".to_string(),
                                    }
                                } else {
                                    div { class: "w-full h-full bg-gradient-to-br from-violet-500/25 to-primary/25 text-primary flex items-center justify-center",
                                        UsersIcon { class: "w-8 h-8".to_string() }
                                    }
                                }
                            }
                            div { class: "pt-8 min-w-0",
                                div { class: "flex items-center gap-2 flex-wrap",
                                    h2 { class: "nb-font-editorial text-xl sm:text-2xl font-bold truncate",
                                        "{display_name}"
                                    }
                                    if !matches!(membership_status, community_store::MembershipStatus::None) {
                                        UserRoleBadge { role: user_role.clone() }
                                    }
                                }
                                p { class: "text-xs font-mono text-muted-foreground", "n/{comm.d_tag}" }
                            }
                        }

                        div { class: "flex items-center gap-2 flex-wrap shrink-0",
                            if is_owner {
                                Link {
                                    to: crate::route_paths::community_new((Some(comm.naddr.clone())).as_deref()),
                                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg border border-border hover:bg-accent text-xs font-medium transition",
                                    EditIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Edit"
                                }
                            }
                            JoinButton {
                                community: comm.clone(),
                                membership_status: membership_status.clone(),
                                compact: true,
                            }
                        }
                    }
                }

                // 2-Column Body: Focused Feed (or Mod Center) + Sticky Right Sidebar
                div { class: "flex items-start gap-6",
                    // Left column
                    div {
                        id: "{container_id}",
                        class: "flex-1 min-w-0 max-w-[740px] space-y-4",

                        if *active_view.read() == CommunityViewTab::ModCenter && is_mod {
                            CommunityModCenter {
                                community: comm.clone(),
                                pending_posts: pending_posts.read().clone(),
                                removed_posts: removed_posts.read().clone(),
                                on_close: move |_| active_view.set(CommunityViewTab::Feed),
                                on_updated: move |_| {
                                    refresh_nonce.bump();
                                },
                            }
                        } else {
                            // Inline composer
                            CommunityPostComposerInline {
                                community: comm.clone(),
                                on_success: move |_| {
                                    refresh_nonce.bump();
                                },
                            }

                            // Feed controls bar: Sort + Approved/All + WoT + Search
                            div { class: "flex flex-col sm:flex-row sm:items-center gap-2.5 justify-between",
                                div { class: "flex items-center gap-1.5 overflow-x-auto scrollbar-hide",
                                    for (mode, label, icon_kind) in [
                                        (CommunitySort::Hot, "Hot", "flame"),
                                        (CommunitySort::New, "New", "sparkles"),
                                        (CommunitySort::Top, "Top", "top"),
                                        (CommunitySort::Zapped, "Zapped", "zap"),
                                    ] {
                                        {
                                            let active = cur_sort == mode;
                                            rsx! {
                                                button {
                                                    key: "sort-{label}",
                                                    r#type: "button",
                                                    class: if active {
                                                        "inline-flex items-center gap-1 px-3 py-1 rounded-full text-xs font-semibold bg-foreground text-background transition shrink-0 cursor-pointer"
                                                    } else {
                                                        "inline-flex items-center gap-1 px-3 py-1 rounded-full text-xs font-medium bg-muted/60 text-muted-foreground hover:text-foreground hover:bg-accent transition shrink-0 cursor-pointer"
                                                    },
                                                    onclick: move |_| sort_mode.set(mode),
                                                    match icon_kind {
                                                        "flame" => rsx! { FlameIcon { class: "w-3.5 h-3.5".to_string() } },
                                                        "sparkles" => rsx! { SparklesIcon { class: "w-3.5 h-3.5".to_string() } },
                                                        "top" => rsx! { TrendingUpIcon { class: "w-3.5 h-3.5".to_string() } },
                                                        _ => rsx! { ZapIcon { class: "w-3.5 h-3.5".to_string() } },
                                                    }
                                                    "{label}"
                                                }
                                            }
                                        }
                                    }

                                    div { class: "w-px h-4 bg-border mx-0.5 shrink-0" }

                                    button {
                                        r#type: "button",
                                        class: if filter_mode == CommunityApprovalFilter::ApprovedOnly {
                                            "px-2.5 py-1 rounded-full text-xs font-semibold bg-primary/15 text-primary transition shrink-0 cursor-pointer"
                                        } else {
                                            "px-2.5 py-1 rounded-full text-xs font-medium bg-muted/60 text-muted-foreground hover:text-foreground transition shrink-0 cursor-pointer"
                                        },
                                        onclick: move |_| {
                                            let next = if *approval_filter.peek() == CommunityApprovalFilter::ApprovedOnly {
                                                CommunityApprovalFilter::All
                                            } else {
                                                CommunityApprovalFilter::ApprovedOnly
                                            };
                                            approval_filter.set(next);
                                        },
                                        if filter_mode == CommunityApprovalFilter::ApprovedOnly {
                                            "Approved"
                                        } else {
                                            {tr("spaces.all_posts")}
                                        }
                                    }

                                    WotTogglePill {
                                        active: is_wot,
                                        compact: true,
                                        on_toggle: move |_| {
                                            let cur = *wot_only.peek();
                                            wot_only.set(!cur);
                                        },
                                    }
                                }

                                // In-community search
                                div { class: "relative w-full sm:w-48 shrink-0",
                                    SearchIcon { class: "w-3.5 h-3.5 text-muted-foreground absolute left-2.5 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                                    input {
                                        r#type: "text",
                                        class: "w-full pl-8 pr-7 py-1.5 rounded-full bg-muted/60 border border-transparent focus:border-primary/40 focus:bg-background text-xs focus:outline-hidden transition",
                                        placeholder: "Filter posts…",
                                        value: "{search_query}",
                                        oninput: move |e| search_query.set(e.value()),
                                    }
                                    if !search_query.read().is_empty() {
                                        button {
                                            r#type: "button",
                                            class: "absolute right-2 top-1/2 -translate-y-1/2 text-muted-foreground hover:text-foreground cursor-pointer",
                                            onclick: move |_| search_query.set(String::new()),
                                            CloseIcon { class: "w-3 h-3".to_string() }
                                        }
                                    }
                                }
                            }

                            NewItemsNotice {
                                count: *new_items.count.read(),
                                singular: "post",
                                plural: "posts",
                                on_show: move |_| new_items.show.call(()),
                            }

                            // Pinned Posts Strip (`34554`)
                            if !pinned_posts_list.is_empty() {
                                div { class: "space-y-2.5",
                                    div { class: "flex items-center gap-1.5 text-xs font-bold uppercase tracking-wider text-primary px-1",
                                        PinIcon { class: "w-3.5 h-3.5".to_string(), filled: true }
                                        "Pinned Posts"
                                    }
                                    for p in pinned_posts_list.iter() {
                                        CommunityPostCard {
                                            key: "pin-{p.id}",
                                            post: p.clone(),
                                            community: comm.clone(),
                                            is_pinned: true,
                                            show_moderation: is_mod && matches!(p.approval_status, ApprovalStatus::Pending),
                                            on_reply_success: move |_| {
                                                refresh_nonce.bump();
                                            },
                                            on_moderation_complete: move |_| {
                                                refresh_nonce.bump();
                                            },
                                        }
                                    }
                                }
                            }

                            // Main Posts List
                            if *loading_posts.read() && regular_posts.is_empty() && pinned_posts_list.is_empty() {
                                div { class: "space-y-3",
                                    for idx in 0..4 {
                                        CommunityPostCardSkeleton { key: "post-skel-{idx}" }
                                    }
                                }
                            } else if regular_posts.is_empty() && pinned_posts_list.is_empty() {
                                div { class: "rounded-2xl border border-border bg-card p-10 text-center space-y-2",
                                    h3 { class: "text-base font-semibold",
                                        if !q_lower.is_empty() {
                                            "No posts match \"{search_query.read()}\""
                                        } else if filter_mode == CommunityApprovalFilter::ApprovedOnly {
                                            "No approved posts yet"
                                        } else {
                                            "No posts in this community yet"
                                        }
                                    }
                                    p { class: "text-xs text-muted-foreground",
                                        if filter_mode == CommunityApprovalFilter::ApprovedOnly {
                                            "Be the first to start a discussion, or switch to All posts to see pending items."
                                        } else {
                                            "Start the first conversation above."
                                        }
                                    }
                                }
                            } else {
                                CommunityPostFeedWindow {
                                    posts: regular_posts,
                                    community: comm.clone(),
                                    is_mod,
                                    on_reply_success: move |_| {
                                        refresh_nonce.bump();
                                    },
                                    on_moderation_complete: move |_| {
                                        refresh_nonce.bump();
                                    },
                                }

                                if *pagination_loading.read() {
                                    div { class: "space-y-3 pt-1",
                                        for idx in 0..2 {
                                            CommunityPostCardSkeleton { key: "more-post-skel-{idx}" }
                                        }
                                    }
                                } else if *pagination_error.read() {
                                    LoadMoreNotice {
                                        on_retry: move |_| load_more_cb.call(()),
                                    }
                                }

                                if *has_more.read() {
                                    div { id: "{sentinel_id}", class: "h-12" }
                                }
                            }
                        }
                    }

                    // Right sticky desktop sidebar (.scrollbar-minimal per design system §3)
                    aside { class: "hidden lg:block w-[320px] shrink-0 sticky top-[68px] max-h-[calc(100dvh-84px)] overflow-y-auto scrollbar-minimal space-y-4 pb-6 pr-1",
                        {render_sidebar_cards()}
                    }
                }
            }

            // Mobile Community Info Sheet (.scrollbar-styled)
            if *show_info_sheet.read() {
                Sheet {
                    open: true,
                    on_open_change: move |open: bool| {
                        if !open {
                            show_info_sheet.set(false);
                        }
                    },
                    SheetContent {
                        side: SheetSide::Right,
                        class: "p-0 w-full max-w-sm flex flex-col max-h-dvh".to_string(),
                        aria_label: "Community Info & Rules",
                        div { class: "px-4 py-3.5 border-b border-border flex items-center justify-between shrink-0",
                            h2 { class: "text-sm font-bold truncate", "{display_name}" }
                            button {
                                r#type: "button",
                                aria_label: "Close",
                                class: "p-1.5 rounded-lg hover:bg-accent text-muted-foreground cursor-pointer",
                                onclick: move |_| show_info_sheet.set(false),
                                CloseIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                        div { class: "flex-1 min-h-0 overflow-y-auto scrollbar-styled p-4 space-y-4",
                            {render_sidebar_cards()}
                        }
                    }
                }
            }

            // Moderator WoT Trust Sheet
            if let Some((pk, name)) = trust_sheet_target.read().clone()
                && *trust_sheet_open.read()
            {
                ProfileTrustSheet {
                    open: trust_sheet_open,
                    pubkey_hex: pk,
                    display_name: name,
                    ore_stats: empty_ore,
                }
            }
        }
    }
}

/// Batch-hydrate interaction counts (local DB first, then bounded micro-batches)
/// for loaded NIP-72 page posts so Hot/Top/Zapped sort reactively as counts arrive.
async fn hydrate_community_post_counts(event_ids: Vec<EventId>, session_gen: u64) {
    if event_ids.is_empty() || !auth_store::session_current(session_gen) {
        return;
    }
    let Some(port) = crate::lifecycle::engagement_port() else {
        return;
    };
    let local = port.fetch_local_db_counts(event_ids.clone()).await;
    if !auth_store::session_current(session_gen) {
        return;
    }
    if !local.is_empty() {
        crate::hooks::merge_global_interactions_batch(&local);
    }
    for chunk in event_ids.chunks(25) {
        if !auth_store::session_current(session_gen) {
            return;
        }
        if let Ok(remote) = port
            .fetch_interaction_counts_batch_micro(chunk.to_vec(), 5)
            .await
            && auth_store::session_current(session_gen)
            && !remote.is_empty()
        {
            crate::hooks::merge_global_interactions_batch(&remote);
        }
    }
}

/// Windowed feed list keeping mounted DOM nodes bounded on deep NIP-72 feeds.
#[component]
fn CommunityPostFeedWindow(
    posts: Vec<CommunityPost>,
    community: Community,
    is_mod: bool,
    on_reply_success: EventHandler<String>,
    on_moderation_complete: EventHandler<()>,
) -> Element {
    let list_container_id = use_hook(|| format!("community-posts-window-{}", uuid::Uuid::new_v4()));
    let head_key = posts.first().map(|p| p.id.clone());
    let slice = use_windowed_list_scoped(
        posts.len(),
        head_key,
        Some(list_container_id.clone()),
        WindowConfig::FEED,
    );
    let visible = &posts[slice.range()];

    rsx! {
        div { id: "{list_container_id}", class: "space-y-3",
            if slice.top_spacer_px > 0.0 {
                div {
                    style: "height: {slice.top_spacer_px}px;",
                    "aria-hidden": "true",
                }
            }
            for (offset, p) in visible.iter().enumerate() {
                div {
                    key: "{p.id}",
                    class: "nb-virtual-item",
                    "data-virtual-index": "{slice.start + offset}",
                    CommunityPostCard {
                        post: p.clone(),
                        community: community.clone(),
                        show_moderation: is_mod && matches!(p.approval_status, ApprovalStatus::Pending),
                        on_reply_success: move |id| on_reply_success.call(id),
                        on_moderation_complete: move |_| on_moderation_complete.call(()),
                    }
                }
            }
            if slice.bottom_spacer_px > 0.0 {
                div {
                    style: "height: {slice.bottom_spacer_px}px;",
                    "aria-hidden": "true",
                }
            }
        }
    }
}
