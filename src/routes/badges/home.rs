//! Badges Gallery Hub (`/badges`, `Section::Badges`).
//!
//! NIP-58 Badges experience:
//! - Unified `52px` frosted header (zero redundant page-level `Create` button;
//!   covered by global `+` Keystone; keeps empty-state CTA per Design System §5)
//! - Smart default tab: `My Showcase` when signed in, `Discover` when signed out
//! - Preloaded `Pending` count badge in tab bar + optimistic Accept & persisted Hide
//! - `My Showcase`: DB-first batched load, Move Up/Down priority reorder, non-jumping Showcase toggle
//! - `Discover`: `Following · Global` segmented toggle + `WotTogglePill` + working `Load More`
//! - `Created`: Creator's badges with direct `Award` (`BadgeAwardSheet`) and `Edit` CTAs
use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{
    AlertTriangleIcon, AwardIcon, CheckIcon, ChevronDownIcon, ChevronUpIcon, EditIcon, EyeOffIcon,
    RefreshIcon, SearchIcon, XIcon,
};
use crate::components::{
    BadgeAwardSheet, ClientInitializing, PublishQueueIndicator, UserAvatar, WotAuthorCue,
    WotTogglePill,
};
use crate::hooks::{use_author_metadata, use_stale_guard};
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::Route;
use crate::stores::social::wot_store;
use crate::stores::{auth_store, nostr_client, relay};
use crate::utils::nip58::{self, BadgeAward, BadgeDefinition, ProfileBadgeEntry};
use crate::utils::truncate_pubkey;
use crate::utils::validation::is_valid_http_url;
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr_sdk::prelude::PublicKey;
use std::collections::HashSet;
use std::time::Duration;

const DISCOVER_PAGE_SIZE: usize = 36;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BadgesTab {
    MyShowcase,
    Pending,
    Discover,
    Created,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DiscoverScope {
    Following,
    Global,
}

#[derive(Clone, Debug, PartialEq)]
struct ShowcaseRow {
    entry: ProfileBadgeEntry,
    badge: BadgeDefinition,
    visible: bool,
}

#[component]
pub fn BadgesHome() -> Element {
    let toast = consume_toast();
    let initial_signed_in = *nostr_client::HAS_SIGNER.peek()
        || auth_store::AUTH_STATE.peek().is_authenticated;
    let mut active_tab = use_signal(move || {
        if initial_signed_in {
            BadgesTab::MyShowcase
        } else {
            BadgesTab::Discover
        }
    });
    let mut discover_scope = use_signal(|| DiscoverScope::Global);
    let mut wot_only = use_signal(|| false);
    let mut search_open = use_signal(|| false);
    let mut search_query = use_signal(String::new);

    // Tab data
    let mut showcase_rows = use_signal(Vec::<ShowcaseRow>::new);
    let mut unloaded_showcase_entries = use_signal(Vec::<ProfileBadgeEntry>::new);
    let mut pending_awards = use_signal(Vec::<(BadgeAward, Option<BadgeDefinition>)>::new);
    let mut discover_badges = use_signal(Vec::<BadgeDefinition>::new);
    let mut discover_has_more = use_signal(|| false);
    let mut discover_loading_more = use_signal(|| false);
    let mut created_badges = use_signal(Vec::<BadgeDefinition>::new);

    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut reordering = use_signal(|| false);
    let mut toggling_coord = use_signal(|| None::<String>);
    let mut awarding_badge = use_signal(|| None::<BadgeDefinition>);

    let refresh_trigger = use_stale_guard();
    let tab_guard = use_stale_guard();
    let pending_preload_guard = use_stale_guard();

    let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let is_authenticated = auth_store::AUTH_STATE.read().is_authenticated;
    let user_pubkey = auth_store::get_pubkey();

    // Preload Pending badge count immediately on mount when signed in so the
    // tab badge count is accurate before visiting the Pending tab.
    use_effect(move || {
        let _ = refresh_trigger.track();
        let init = *nostr_client::CLIENT_INITIALIZED.read();
        let signer_ready = *nostr_client::HAS_SIGNER.read();
        let relays_ready = *relay::USER_RELAYS_APPLIED.read();
        if !init || !signer_ready {
            pending_awards.set(Vec::new());
            return;
        }
        let Some(pk) = auth_store::get_pubkey() else {
            return;
        };
        let stamp = pending_preload_guard.bump();
        spawn(async move {
            if !relays_ready {
                let _ = relay::wait_for_user_relays(Duration::from_secs(4), "badges_pending").await;
                if pending_preload_guard.is_stale(stamp) {
                    return;
                }
            }
            let (awards_res, accepted_res) = futures::future::join(
                nip58::fetch_pending_badge_awards(&pk),
                nip58::fetch_profile_badges(&pk),
            )
            .await;
            if pending_preload_guard.is_stale(stamp) {
                return;
            }
            if let Ok(awards) = awards_res {
                let accepted: HashSet<String> = accepted_res
                    .unwrap_or_default()
                    .into_iter()
                    .map(|e| e.definition_coordinate)
                    .collect();
                let pk_hex = crate::utils::nips::nip19::parse_pubkey(&pk)
                    .map(|p| p.to_hex())
                    .unwrap_or_else(|| pk.clone());
                let hidden = nip58::get_hidden_pending_awards(&pk_hex);

                // Deduplicate by coordinate (keep newest award per badge)
                let mut seen_coords = HashSet::new();
                let mut filtered_awards: Vec<BadgeAward> = awards
                    .into_iter()
                    .filter(|a| {
                        !accepted.contains(&a.definition_coordinate)
                            && !hidden.contains(&a.event_id)
                            && seen_coords.insert(a.definition_coordinate.clone())
                    })
                    .collect();
                filtered_awards.sort_compact_by_key(|a| std::cmp::Reverse(a.created_at));

                let coords: Vec<String> = filtered_awards
                    .iter()
                    .map(|a| a.definition_coordinate.clone())
                    .collect();
                let defs = nip58::fetch_badges_by_coordinates_batch(&coords).await;
                if pending_preload_guard.is_stale(stamp) {
                    return;
                }
                let paired = filtered_awards
                    .into_iter()
                    .map(|a| {
                        let def = defs.get(&a.definition_coordinate).cloned();
                        (a, def)
                    })
                    .collect();
                pending_awards.set(paired);
            }
        });
    });

    // Main tab data loader (batched DB-first fetches, gated on readiness + use_stale_guard)
    use_effect(move || {
        let _ = refresh_trigger.track();
        let tab = *active_tab.read();
        let disc_scope = *discover_scope.read();
        let init = *nostr_client::CLIENT_INITIALIZED.read();
        let signer_ready = *nostr_client::HAS_SIGNER.read();
        let relays_ready = *relay::USER_RELAYS_APPLIED.read();
        if !init {
            return;
        }
        let stamp = tab_guard.bump();
        loading.set(true);
        error.set(None);
        let pubkey = auth_store::get_pubkey();

        spawn(async move {
            if matches!(tab, BadgesTab::MyShowcase | BadgesTab::Pending | BadgesTab::Created)
                && signer_ready
                && !relays_ready
            {
                let _ = relay::wait_for_user_relays(Duration::from_secs(4), "badges").await;
                if tab_guard.is_stale(stamp) {
                    return;
                }
            }

            match tab {
                BadgesTab::MyShowcase => {
                    if let Some(pk) = pubkey {
                        match nip58::fetch_profile_badges(&pk).await {
                            Ok(entries) => {
                                let coords: Vec<String> = entries
                                    .iter()
                                    .map(|e| e.definition_coordinate.clone())
                                    .collect();
                                let defs = nip58::fetch_badges_by_coordinates_batch(&coords).await;
                                if tab_guard.is_stale(stamp) {
                                    return;
                                }
                                let mut rows: Vec<ShowcaseRow> = Vec::new();
                                let mut unloaded: Vec<ProfileBadgeEntry> = Vec::new();
                                for entry in entries {
                                    if let Some(badge) = defs.get(&entry.definition_coordinate) {
                                        rows.push(ShowcaseRow {
                                            entry,
                                            badge: badge.clone(),
                                            visible: true,
                                        });
                                    } else {
                                        unloaded.push(entry);
                                    }
                                }
                                showcase_rows.set(rows);
                                unloaded_showcase_entries.set(unloaded);
                            }
                            Err(e) => {
                                if !tab_guard.is_stale(stamp) {
                                    error.set(Some(e));
                                }
                            }
                        }
                    } else {
                        showcase_rows.set(Vec::new());
                        unloaded_showcase_entries.set(Vec::new());
                    }
                }
                BadgesTab::Pending => {
                    // Handled by the preloader above; wait briefly only if empty on first mount.
                }
                BadgesTab::Discover => {
                    let authors_opt = if disc_scope == DiscoverScope::Following {
                        if let Some(pk) = pubkey {
                            let contacts = nostr_client::fetch_contacts(pk)
                                .await
                                .unwrap_or_default();
                            let pks: Vec<PublicKey> = contacts
                                .iter()
                                .filter_map(|c| PublicKey::parse(c).ok())
                                .collect();
                            Some(pks)
                        } else {
                            Some(Vec::new())
                        }
                    } else {
                        None
                    };
                    match nip58::fetch_recent_badges_paginated(
                        None,
                        authors_opt,
                        DISCOVER_PAGE_SIZE,
                    )
                    .await
                    {
                        Ok(list) => {
                            if tab_guard.is_stale(stamp) {
                                return;
                            }
                            discover_has_more.set(list.len() >= DISCOVER_PAGE_SIZE / 2);
                            discover_badges.set(list);
                        }
                        Err(e) => {
                            if !tab_guard.is_stale(stamp) {
                                error.set(Some(e));
                            }
                        }
                    }
                }
                BadgesTab::Created => {
                    if let Some(pk) = pubkey {
                        match nip58::fetch_badges_by_issuer(&pk).await {
                            Ok(list) => {
                                if !tab_guard.is_stale(stamp) {
                                    created_badges.set(list);
                                }
                            }
                            Err(e) => {
                                if !tab_guard.is_stale(stamp) {
                                    error.set(Some(e));
                                }
                            }
                        }
                    } else {
                        created_badges.set(Vec::new());
                    }
                }
            }
            if !tab_guard.is_stale(stamp) {
                loading.set(false);
            }
        });
    });

    let load_more_discover = use_callback(move |_: ()| {
        if *discover_loading_more.peek() || !*discover_has_more.peek() {
            return;
        }
        let oldest = discover_badges.peek().iter().map(|b| b.created_at).min();
        let Some(until) = oldest else {
            return;
        };
        let disc_scope = *discover_scope.peek();
        let stamp = tab_guard.current();
        discover_loading_more.set(true);
        spawn(async move {
            let authors_opt = if disc_scope == DiscoverScope::Following {
                if let Some(pk) = auth_store::get_pubkey() {
                    let contacts = nostr_client::fetch_contacts(pk)
                        .await
                        .unwrap_or_default();
                    Some(
                        contacts
                            .iter()
                            .filter_map(|c| PublicKey::parse(c).ok())
                            .collect(),
                    )
                } else {
                    Some(Vec::new())
                }
            } else {
                None
            };
            if let Ok(more) =
                nip58::fetch_recent_badges_paginated(Some(until), authors_opt, DISCOVER_PAGE_SIZE)
                    .await
                && !tab_guard.is_stale(stamp)
            {
                let mut cur = discover_badges.peek().clone();
                let mut seen: HashSet<String> = cur.iter().map(|b| b.coordinate.clone()).collect();
                let mut added = 0usize;
                for b in more {
                    if seen.insert(b.coordinate.clone()) {
                        cur.push(b);
                        added += 1;
                    }
                }
                discover_has_more.set(added > 0);
                discover_badges.set(cur);
            }
            discover_loading_more.set(false);
        });
    });

    let move_showcase = use_callback(move |(idx, delta): (usize, isize)| {
        if *reordering.peek() {
            return;
        }
        let mut rows = showcase_rows.peek().clone();
        let target = idx as isize + delta;
        if target < 0 || (target as usize) >= rows.len() {
            return;
        }
        let prev = rows.clone();
        rows.swap(idx, target as usize);
        showcase_rows.set(rows.clone());
        let mut ordered_entries: Vec<ProfileBadgeEntry> = rows
            .iter()
            .filter(|r| r.visible)
            .map(|r| r.entry.clone())
            .collect();
        ordered_entries.extend(unloaded_showcase_entries.peek().iter().cloned());
        reordering.set(true);
        let toast_api = toast;
        spawn(async move {
            match nip58::reorder_profile_badges(ordered_entries).await {
                Ok(_) => {
                    toast_api.success(
                        "Badge order updated".to_string(),
                        ToastOptions::new().duration(Duration::from_secs(2)),
                    );
                }
                Err(e) => {
                    showcase_rows.set(prev);
                    toast_api.error(
                        "Failed to reorder badges".to_string(),
                        ToastOptions::new()
                            .description(e)
                            .duration(Duration::from_secs(3)),
                    );
                }
            }
            reordering.set(false);
        });
    });

    // Non-jumping Showcase toggle: keeps card in place with "Hidden from profile" state
    // so users can toggle back without losing their scroll position.
    let toggle_showcase_visibility = use_callback(move |coord: String| {
        if toggling_coord.peek().is_some() {
            return;
        }
        let mut rows = showcase_rows.peek().clone();
        let Some(pos) = rows.iter().position(|r| r.entry.definition_coordinate == coord) else {
            return;
        };
        let next_visible = !rows[pos].visible;
        let entry = rows[pos].entry.clone();
        rows[pos].visible = next_visible;
        showcase_rows.set(rows);
        toggling_coord.set(Some(coord.clone()));
        let toast_api = toast;
        spawn(async move {
            let res = if next_visible {
                nip58::accept_badge(&entry.definition_coordinate, &entry.award_event_id).await
            } else {
                nip58::reject_badge(&entry.definition_coordinate).await
            };
            match res {
                Ok(_) => {
                    toast_api.success(
                        if next_visible {
                            "Restored to profile showcase".to_string()
                        } else {
                            "Hidden from profile showcase".to_string()
                        },
                        ToastOptions::new().duration(Duration::from_secs(2)),
                    );
                }
                Err(e) => {
                    // Roll back visual toggle
                    let mut reverted = showcase_rows.peek().clone();
                    if let Some(r) = reverted
                        .iter_mut()
                        .find(|r| r.entry.definition_coordinate == coord)
                    {
                        r.visible = !next_visible;
                    }
                    showcase_rows.set(reverted);
                    toast_api.error(
                        "Failed to update showcase".to_string(),
                        ToastOptions::new()
                            .description(e)
                            .duration(Duration::from_secs(3)),
                    );
                }
            }
            toggling_coord.set(None);
        });
    });

    if !client_initialized {
        return rsx! { ClientInitializing {} };
    }

    let cur_tab = *active_tab.read();
    let cur_disc_scope = *discover_scope.read();
    let pending_count = pending_awards.read().len();
    let q_lower = search_query.read().trim().to_lowercase();
    let is_loading = *loading.read();
    let apply_wot = cur_tab == BadgesTab::Discover
        && cur_disc_scope == DiscoverScope::Global
        && *wot_only.read()
        && wot_store::is_wot_active();

    let matches_query = |b: &BadgeDefinition| -> bool {
        if q_lower.is_empty() {
            return true;
        }
        b.get_display_name().to_lowercase().contains(&q_lower)
            || b.id.to_lowercase().contains(&q_lower)
            || b.description
                .as_deref()
                .map(|d| d.to_lowercase().contains(&q_lower))
                .unwrap_or(false)
    };

    let user_pk_hex = user_pubkey
        .as_deref()
        .and_then(crate::utils::nips::nip19::parse_pubkey)
        .map(|p| p.to_hex())
        .unwrap_or_default();

    rsx! {
        div { class: "min-h-screen",
            // Unified 52px frosted sticky header (zero redundant page-level Create button)
            div { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-md border-b border-border/70 pt-safe-top lg:pt-0",
                div { class: "h-[52px] px-4 flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-2.5 min-w-0",
                        MobileMenuAvatarTrigger {}
                        h1 { class: "text-lg font-bold tracking-tight truncate", "Badges" }
                    }
                    div { class: "flex items-center gap-1.5 shrink-0",
                        if cur_tab == BadgesTab::Discover && cur_disc_scope == DiscoverScope::Global {
                            WotTogglePill {
                                active: *wot_only.read(),
                                compact: true,
                                on_toggle: move |_| {
                                    let next = !*wot_only.peek();
                                    wot_only.set(next);
                                },
                            }
                        }
                        button {
                            r#type: "button",
                            class: if *search_open.read() {
                                "p-2 rounded-full bg-blue-500/12 text-blue-500 transition cursor-pointer"
                            } else {
                                "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                            },
                            aria_label: "Search badges",
                            onclick: move |_| {
                                let next = !*search_open.peek();
                                search_open.set(next);
                                if !next {
                                    search_query.set(String::new());
                                }
                            },
                            SearchIcon { class: "w-4 h-4".to_string() }
                        }
                        button {
                            r#type: "button",
                            class: "p-2 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer disabled:opacity-50",
                            aria_label: "Refresh badges",
                            disabled: is_loading,
                            onclick: move |_| {
                                let _ = refresh_trigger.bump();
                            },
                            RefreshIcon {
                                class: if is_loading {
                                    "w-4 h-4 animate-spin".to_string()
                                } else {
                                    "w-4 h-4".to_string()
                                },
                            }
                        }
                        div { class: "lg:hidden",
                            PublishQueueIndicator {}
                        }
                    }
                }

                if *search_open.read() {
                    div { class: "px-4 pb-2.5",
                        div { class: "relative",
                            SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                            input {
                                class: "w-full pl-9 pr-8 py-1.5 rounded-full bg-muted/70 border border-border/60 text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                r#type: "search",
                                placeholder: "Search badges by name or description...",
                                value: "{search_query}",
                                oninput: move |e| search_query.set(e.value()),
                            }
                            if !search_query.read().is_empty() {
                                button {
                                    r#type: "button",
                                    class: "absolute right-2.5 top-1/2 -translate-y-1/2 text-muted-foreground hover:text-foreground cursor-pointer",
                                    onclick: move |_| search_query.set(String::new()),
                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                        }
                    }
                }

                // Underline tabs: My Showcase · Pending · Discover · Created
                div { class: "flex border-t border-border/50 px-2 overflow-x-auto scrollbar-hide",
                    if is_authenticated && has_signer {
                        BadgeTabButton {
                            label: "My Showcase",
                            active: cur_tab == BadgesTab::MyShowcase,
                            onclick: move |_| active_tab.set(BadgesTab::MyShowcase),
                        }
                        BadgeTabButton {
                            label: "Pending",
                            active: cur_tab == BadgesTab::Pending,
                            badge_count: Some(pending_count),
                            onclick: move |_| active_tab.set(BadgesTab::Pending),
                        }
                    }
                    BadgeTabButton {
                        label: "Discover",
                        active: cur_tab == BadgesTab::Discover,
                        onclick: move |_| active_tab.set(BadgesTab::Discover),
                    }
                    if is_authenticated && has_signer {
                        BadgeTabButton {
                            label: "Created",
                            active: cur_tab == BadgesTab::Created,
                            onclick: move |_| active_tab.set(BadgesTab::Created),
                        }
                    }
                }
            }

            div { class: "p-4 space-y-4",
                if let Some(err) = error.read().as_ref() {
                    div { class: "flex flex-col items-center justify-center py-16 text-center space-y-3",
                        div { class: "w-14 h-14 rounded-full nb-orb-surface flex items-center justify-center text-destructive",
                            AlertTriangleIcon { class: "w-7 h-7".to_string() }
                        }
                        p { class: "text-sm font-semibold", "Could not load badges" }
                        p { class: "text-xs text-muted-foreground max-w-sm", "{err}" }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 rounded-full bg-blue-500 text-white text-xs font-semibold hover:bg-blue-600 transition cursor-pointer",
                            onclick: move |_| {
                                let _ = refresh_trigger.bump();
                            },
                            "Try Again"
                        }
                    }
                } else if is_loading && cur_tab != BadgesTab::Pending {
                    div { class: "grid grid-cols-2 sm:grid-cols-3 gap-3.5",
                        for i in 0..6 {
                            BadgeCardSkeleton { key: "bskel-{i}" }
                        }
                    }
                } else {
                    match cur_tab {
                        BadgesTab::MyShowcase => {
                            let rows: Vec<(usize, ShowcaseRow)> = showcase_rows
                                .read()
                                .iter()
                                .enumerate()
                                .filter(|(_, r)| matches_query(&r.badge))
                                .map(|(i, r)| (i, r.clone()))
                                .collect();
                            let total_rows = showcase_rows.read().len();
                            if rows.is_empty() {
                                rsx! {
                                    BadgesEmptyState {
                                        title: if q_lower.is_empty() { "No showcase badges yet" } else { "No matching badges" },
                                        subtitle: if q_lower.is_empty() {
                                            "Accept pending badge awards to display them on your Nostr profile."
                                        } else {
                                            "Try clearing your search query."
                                        },
                                        cta: if pending_count > 0 {
                                            Some(rsx! {
                                                button {
                                                    r#type: "button",
                                                    class: "px-4 py-2 rounded-full bg-blue-500 text-white text-xs font-semibold hover:bg-blue-600 transition cursor-pointer",
                                                    onclick: move |_| active_tab.set(BadgesTab::Pending),
                                                    "Review {pending_count} Pending Award(s)"
                                                }
                                            })
                                        } else {
                                            None
                                        },
                                    }
                                }
                            } else {
                                rsx! {
                                    p { class: "text-xs text-muted-foreground",
                                        "Reorder to set priority on your profile (first 8 display inline). Toggle visibility without leaving this list."
                                    }
                                    div { class: "space-y-2.5",
                                        for (idx, row) in rows {
                                            {
                                                let coord = row.entry.definition_coordinate.clone();
                                                let naddr = row.badge.naddr.clone();
                                                let busy = toggling_coord.read().as_deref() == Some(coord.as_str());
                                                rsx! {
                                                    div {
                                                        key: "sc-{coord}",
                                                        class: if row.visible {
                                                            "flex items-center gap-3 p-3 rounded-2xl bg-card border border-border/70 shadow-xs transition"
                                                        } else {
                                                            "flex items-center gap-3 p-3 rounded-2xl bg-muted/40 border border-border/50 opacity-70 transition"
                                                        },
                                                        // Priority up/down controls
                                                        div { class: "flex flex-col gap-0.5 shrink-0",
                                                            button {
                                                                r#type: "button",
                                                                class: "p-1 rounded hover:bg-accent text-muted-foreground hover:text-foreground disabled:opacity-30 cursor-pointer",
                                                                disabled: idx == 0 || *reordering.read(),
                                                                aria_label: "Move badge up",
                                                                onclick: move |_| move_showcase.call((idx, -1)),
                                                                ChevronUpIcon { class: "w-3.5 h-3.5".to_string() }
                                                            }
                                                            button {
                                                                r#type: "button",
                                                                class: "p-1 rounded hover:bg-accent text-muted-foreground hover:text-foreground disabled:opacity-30 cursor-pointer",
                                                                disabled: idx + 1 >= total_rows || *reordering.read(),
                                                                aria_label: "Move badge down",
                                                                onclick: move |_| move_showcase.call((idx, 1)),
                                                                ChevronDownIcon { class: "w-3.5 h-3.5".to_string() }
                                                            }
                                                        }
                                                        Link {
                                                            to: Route::BadgeDetail { naddr },
                                                            class: "flex items-center gap-3 flex-1 min-w-0",
                                                            div { class: "w-12 h-12 rounded-xl bg-muted border border-border/60 overflow-hidden flex items-center justify-center shrink-0 p-1",
                                                                if let Some(img) = row.badge.get_thumbnail().filter(|u| is_valid_http_url(u)) {
                                                                    img {
                                                                        src: "{img}",
                                                                        alt: "{row.badge.get_display_name()}",
                                                                        class: "w-full h-full object-contain",
                                                                    }
                                                                } else {
                                                                    AwardIcon { class: "w-5 h-5 text-blue-500".to_string() }
                                                                }
                                                            }
                                                            div { class: "min-w-0 flex-1",
                                                                div { class: "text-sm font-semibold truncate", "{row.badge.get_display_name()}" }
                                                                if let Some(ref desc) = row.badge.description {
                                                                    div { class: "text-xs text-muted-foreground truncate", "{desc}" }
                                                                }
                                                            }
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            class: if row.visible {
                                                                "inline-flex items-center gap-1 px-3 py-1.5 rounded-full bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 hover:bg-destructive/10 hover:text-destructive text-xs font-semibold shrink-0 transition cursor-pointer disabled:opacity-50"
                                                            } else {
                                                                "inline-flex items-center gap-1 px-3 py-1.5 rounded-full bg-muted hover:bg-blue-500/12 hover:text-blue-500 text-muted-foreground text-xs font-semibold shrink-0 transition cursor-pointer disabled:opacity-50"
                                                            },
                                                            disabled: busy,
                                                            onclick: move |_| toggle_showcase_visibility.call(coord.clone()),
                                                            if row.visible {
                                                                CheckIcon { class: "w-3.5 h-3.5".to_string() }
                                                                "Shown"
                                                            } else {
                                                                EyeOffIcon { class: "w-3.5 h-3.5".to_string() }
                                                                "Hidden"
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
                        BadgesTab::Pending => {
                            let awards = pending_awards.read().clone();
                            if awards.is_empty() {
                                rsx! {
                                    BadgesEmptyState {
                                        title: "No pending badge awards",
                                        subtitle: "Verified NIP-58 awards sent to your pubkey will appear here for you to accept or dismiss.",
                                        cta: None,
                                    }
                                }
                            } else {
                                rsx! {
                                    div { class: "space-y-3",
                                        for (award, badge_opt) in awards {
                                            PendingAwardRow {
                                                key: "pa-{award.event_id}",
                                                award: award.clone(),
                                                badge: badge_opt.clone(),
                                                on_accepted: {
                                                    let aw_id = award.event_id.clone();
                                                    let coord = award.definition_coordinate.clone();
                                                    let b_opt = badge_opt.clone();
                                                    move |_| {
                                                        let mut next_p = pending_awards.peek().clone();
                                                        next_p.retain(|(a, _)| a.event_id != aw_id);
                                                        pending_awards.set(next_p);
                                                        if let Some(b) = b_opt.clone() {
                                                            let mut sc = showcase_rows.peek().clone();
                                                            if !sc.iter().any(|r| r.entry.definition_coordinate == coord) {
                                                                sc.push(ShowcaseRow {
                                                                    entry: ProfileBadgeEntry {
                                                                        definition_coordinate: coord.clone(),
                                                                        award_event_id: aw_id.clone(),
                                                                    },
                                                                    badge: b,
                                                                    visible: true,
                                                                });
                                                                showcase_rows.set(sc);
                                                            }
                                                        }
                                                    }
                                                },
                                                on_dismissed: {
                                                    let aw_id = award.event_id.clone();
                                                    let pk_h = user_pk_hex.clone();
                                                    move |_| {
                                                        if !pk_h.is_empty() {
                                                            nip58::hide_pending_award(&pk_h, &aw_id);
                                                        }
                                                        let mut next_p = pending_awards.peek().clone();
                                                        next_p.retain(|(a, _)| a.event_id != aw_id);
                                                        pending_awards.set(next_p);
                                                    }
                                                },
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        BadgesTab::Discover => {
                            let filtered: Vec<BadgeDefinition> = discover_badges
                                .read()
                                .iter()
                                .filter(|b| {
                                    matches_query(b)
                                        && (!apply_wot || wot_store::is_known_or_trusted(&b.pubkey))
                                })
                                .cloned()
                                .collect();
                            rsx! {
                                // Following / Global scope switcher
                                div { class: "flex items-center justify-between gap-2",
                                    div { class: "inline-flex items-center p-0.5 rounded-full bg-muted/70 border border-border/60",
                                        for (sc, lbl) in [
                                            (DiscoverScope::Following, "Following"),
                                            (DiscoverScope::Global, "Global"),
                                        ] {
                                            {
                                                let active = cur_disc_scope == sc;
                                                rsx! {
                                                    button {
                                                        key: "dsc-{lbl}",
                                                        r#type: "button",
                                                        class: if active {
                                                            "px-3.5 py-1 rounded-full text-xs font-semibold bg-background text-foreground shadow-2xs transition cursor-pointer"
                                                        } else {
                                                            "px-3.5 py-1 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer"
                                                        },
                                                        onclick: move |_| discover_scope.set(sc),
                                                        "{lbl}"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    span { class: "text-xs text-muted-foreground tabular-nums",
                                        "{filtered.len()} badge(s)"
                                    }
                                }

                                if filtered.is_empty() {
                                    BadgesEmptyState {
                                        title: if apply_wot { "No badges from your Web of Trust on this page" } else { "No badges found" },
                                        subtitle: if apply_wot {
                                            "Show all badges or load older definitions."
                                        } else {
                                            "NIP-58 badge definitions created across Nostr appear here."
                                        },
                                        cta: if apply_wot {
                                            Some(rsx! {
                                                button {
                                                    r#type: "button",
                                                    class: "px-4 py-2 rounded-full bg-blue-500 text-white text-xs font-semibold hover:bg-blue-600 transition cursor-pointer",
                                                    onclick: move |_| wot_only.set(false),
                                                    "Show all badges"
                                                }
                                            })
                                        } else {
                                            None
                                        },
                                    }
                                } else {
                                    div { class: "grid grid-cols-2 sm:grid-cols-3 gap-3.5",
                                        for badge in filtered {
                                            BadgeGalleryCard {
                                                key: "disc-{badge.coordinate}",
                                                badge,
                                                show_wot_cue: cur_disc_scope == DiscoverScope::Global,
                                            }
                                        }
                                    }
                                    if *discover_has_more.read() {
                                        div { class: "pt-2 flex justify-center",
                                            button {
                                                r#type: "button",
                                                class: "px-5 py-2 rounded-full bg-muted hover:bg-accent text-xs font-semibold transition cursor-pointer disabled:opacity-50",
                                                disabled: *discover_loading_more.read(),
                                                onclick: move |_| load_more_discover.call(()),
                                                if *discover_loading_more.read() {
                                                    "Loading more..."
                                                } else {
                                                    "Load More"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                        BadgesTab::Created => {
                            let filtered: Vec<BadgeDefinition> = created_badges
                                .read()
                                .iter()
                                .filter(|b| matches_query(b))
                                .cloned()
                                .collect();
                            if filtered.is_empty() {
                                rsx! {
                                    BadgesEmptyState {
                                        title: if q_lower.is_empty() { "You haven't created any badges yet" } else { "No matching created badges" },
                                        subtitle: "Design an emblem once and award it to community members, contributors, or event attendees.",
                                        cta: Some(rsx! {
                                            Link {
                                                to: Route::BadgeNew { edit: None },
                                                class: "px-5 py-2 rounded-full bg-gradient-to-r from-blue-500 to-blue-600 text-white text-xs font-semibold shadow-sm shadow-blue-500/25 hover:opacity-95 transition",
                                                "Create Your First Badge"
                                            }
                                        }),
                                    }
                                }
                            } else {
                                rsx! {
                                    div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3.5",
                                        for badge in filtered {
                                            {
                                                let b_award = badge.clone();
                                                let edit_naddr = badge.naddr.clone();
                                                let detail_naddr = badge.naddr.clone();
                                                rsx! {
                                                    div {
                                                        key: "cr-{badge.coordinate}",
                                                        class: "rounded-2xl bg-card border border-border/60 shadow-xs overflow-hidden flex flex-col",
                                                        Link {
                                                            to: Route::BadgeDetail { naddr: detail_naddr },
                                                            class: "flex items-center gap-3.5 p-3.5 hover:bg-accent/30 transition",
                                                            div { class: "w-14 h-14 rounded-xl bg-gradient-to-br from-blue-500/12 via-muted to-amber-500/10 border border-border/60 flex items-center justify-center p-1.5 shrink-0",
                                                                if let Some(img) = badge.get_thumbnail().filter(|u| is_valid_http_url(u)) {
                                                                    img {
                                                                        src: "{img}",
                                                                        alt: "{badge.get_display_name()}",
                                                                        class: "w-full h-full object-contain",
                                                                    }
                                                                } else {
                                                                    AwardIcon { class: "w-6 h-6 text-blue-500".to_string() }
                                                                }
                                                            }
                                                            div { class: "min-w-0 flex-1",
                                                                h3 { class: "font-semibold text-sm truncate", "{badge.get_display_name()}" }
                                                                if let Some(ref desc) = badge.description {
                                                                    p { class: "text-xs text-muted-foreground line-clamp-2 mt-0.5", "{desc}" }
                                                                }
                                                            }
                                                        }
                                                        div { class: "px-3.5 py-2.5 border-t border-border/50 bg-muted/20 flex items-center gap-2",
                                                            button {
                                                                r#type: "button",
                                                                class: "flex-1 inline-flex items-center justify-center gap-1.5 py-1.5 rounded-full bg-blue-500 hover:bg-blue-600 text-white text-xs font-semibold transition cursor-pointer",
                                                                onclick: move |_| awarding_badge.set(Some(b_award.clone())),
                                                                AwardIcon { class: "w-3.5 h-3.5".to_string() }
                                                                "Award"
                                                            }
                                                            Link {
                                                                to: Route::BadgeNew { edit: Some(edit_naddr) },
                                                                class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-full border border-border hover:bg-accent text-xs font-medium transition",
                                                                EditIcon { class: "w-3.5 h-3.5".to_string() }
                                                                "Edit"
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

            if let Some(b) = awarding_badge.read().clone() {
                BadgeAwardSheet {
                    badge: b,
                    on_close: move |_| awarding_badge.set(None),
                }
            }
        }
    }
}

#[component]
fn BadgeTabButton(
    label: &'static str,
    active: bool,
    onclick: EventHandler<MouseEvent>,
    #[props(default)] badge_count: Option<usize>,
) -> Element {
    rsx! {
        button {
            r#type: "button",
            class: if active {
                "flex-1 py-2.5 px-2 text-xs sm:text-sm font-semibold text-foreground border-b-2 border-blue-500 whitespace-nowrap flex items-center justify-center gap-1.5 transition cursor-pointer"
            } else {
                "flex-1 py-2.5 px-2 text-xs sm:text-sm font-medium text-muted-foreground hover:text-foreground border-b-2 border-transparent whitespace-nowrap flex items-center justify-center gap-1.5 transition cursor-pointer"
            },
            onclick,
            "{label}"
            if let Some(count) = badge_count
                && count > 0
            {
                span { class: "px-1.5 py-0.5 text-[10px] font-bold rounded-full bg-blue-500 text-white tabular-nums",
                    "{count}"
                }
            }
        }
    }
}

#[component]
fn BadgeGalleryCard(badge: BadgeDefinition, #[props(default = false)] show_wot_cue: bool) -> Element {
    let naddr = badge.naddr.clone();
    let issuer_meta = use_author_metadata(badge.pubkey.clone());
    let issuer_name = issuer_meta
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&badge.pubkey));

    rsx! {
        Link {
            to: Route::BadgeDetail { naddr },
            class: "group flex flex-col rounded-2xl bg-card border border-border/60 shadow-xs overflow-hidden hover:border-blue-500/40 transition",
            div { class: "aspect-square bg-gradient-to-br from-blue-500/10 via-muted/60 to-amber-500/10 flex items-center justify-center p-4",
                if let Some(image) = badge.get_thumbnail().filter(|u| is_valid_http_url(u)) {
                    img {
                        src: "{image}",
                        alt: "{badge.get_display_name()}",
                        class: "w-full h-full object-contain group-hover:scale-105 transition-transform duration-300",
                        loading: "lazy",
                    }
                } else {
                    div { class: "w-14 h-14 rounded-2xl nb-orb-surface flex items-center justify-center text-blue-500",
                        AwardIcon { class: "w-7 h-7".to_string() }
                    }
                }
            }
            div { class: "p-3 flex flex-col flex-1 gap-1",
                h3 { class: "font-semibold text-sm text-foreground truncate", "{badge.get_display_name()}" }
                if let Some(ref desc) = badge.description {
                    p { class: "text-xs text-muted-foreground line-clamp-1", "{desc}" }
                }
                div { class: "mt-auto pt-1 flex items-center gap-1 text-[11px] text-muted-foreground min-w-0",
                    span { class: "truncate", "by {issuer_name}" }
                    if show_wot_cue {
                        WotAuthorCue { author_pubkey: badge.pubkey.clone() }
                    }
                }
            }
        }
    }
}

#[component]
fn PendingAwardRow(
    award: BadgeAward,
    badge: Option<BadgeDefinition>,
    on_accepted: EventHandler<()>,
    on_dismissed: EventHandler<()>,
) -> Element {
    let toast = consume_toast();
    let mut accepting = use_signal(|| false);
    let issuer_meta = use_author_metadata(award.issuer.clone());
    let issuer_name = issuer_meta
        .read()
        .as_ref()
        .and_then(crate::stores::profiles::display_name_or_name)
        .unwrap_or_else(|| truncate_pubkey(&award.issuer));
    let issuer_pic = issuer_meta.read().as_ref().and_then(|m| m.picture.clone());
    let badge_name = badge
        .as_ref()
        .map(|b| b.get_display_name().to_string())
        .unwrap_or_else(|| "Badge Award".to_string());
    let naddr = badge.as_ref().map(|b| b.naddr.clone());
    let coord = award.definition_coordinate.clone();
    let ev_id = award.event_id.clone();

    rsx! {
        div { class: "flex items-center gap-3.5 p-3.5 rounded-2xl bg-card border border-border/70 shadow-xs",
            div { class: "w-14 h-14 rounded-xl bg-gradient-to-br from-blue-500/12 via-muted to-amber-500/10 border border-border/60 overflow-hidden flex items-center justify-center p-1.5 shrink-0",
                if let Some(thumb) = badge.as_ref().and_then(|b| b.get_thumbnail()).filter(|u| is_valid_http_url(u)) {
                    img {
                        src: "{thumb}",
                        alt: "{badge_name}",
                        class: "w-full h-full object-contain",
                    }
                } else {
                    AwardIcon { class: "w-6 h-6 text-blue-500".to_string() }
                }
            }
            div { class: "flex-1 min-w-0 space-y-1",
                if let Some(addr) = naddr {
                    Link {
                        to: Route::BadgeDetail { naddr: addr },
                        class: "font-semibold text-sm text-foreground hover:text-blue-500 truncate block transition",
                        "{badge_name}"
                    }
                } else {
                    h3 { class: "font-semibold text-sm truncate", "{badge_name}" }
                }
                div { class: "flex items-center gap-1.5 text-xs text-muted-foreground min-w-0",
                    UserAvatar {
                        picture: issuer_pic,
                        name: issuer_name.clone(),
                        class: "w-4 h-4 rounded-full shrink-0".to_string(),
                    }
                    span { class: "truncate", "Awarded by {issuer_name}" }
                }
            }
            div { class: "flex items-center gap-1.5 shrink-0",
                button {
                    r#type: "button",
                    class: "px-3 py-1.5 rounded-full border border-border hover:bg-accent text-xs font-medium text-muted-foreground transition cursor-pointer",
                    disabled: *accepting.read(),
                    onclick: move |_| on_dismissed.call(()),
                    "Hide"
                }
                button {
                    r#type: "button",
                    class: "px-3.5 py-1.5 rounded-full bg-gradient-to-r from-blue-500 to-blue-600 text-white text-xs font-semibold hover:opacity-95 transition disabled:opacity-50 cursor-pointer",
                    disabled: *accepting.read(),
                    onclick: move |_| {
                        accepting.set(true);
                        let c = coord.clone();
                        let e = ev_id.clone();
                        let toast_api = toast;
                        spawn(async move {
                            match nip58::accept_badge(&c, &e).await {
                                Ok(_) => {
                                    toast_api.success(
                                        "Badge added to your showcase".to_string(),
                                        ToastOptions::new().duration(Duration::from_secs(2)),
                                    );
                                    on_accepted.call(());
                                }
                                Err(err) => {
                                    toast_api.error(
                                        "Failed to accept badge".to_string(),
                                        ToastOptions::new()
                                            .description(err)
                                            .duration(Duration::from_secs(3)),
                                    );
                                }
                            }
                            accepting.set(false);
                        });
                    },
                    if *accepting.read() { "Accepting..." } else { "Accept" }
                }
            }
        }
    }
}

#[component]
fn BadgeCardSkeleton() -> Element {
    rsx! {
        div { class: "rounded-2xl bg-card border border-border/60 overflow-hidden animate-pulse",
            div { class: "aspect-square bg-muted" }
            div { class: "p-3 space-y-2",
                div { class: "h-4 bg-muted rounded w-3/4" }
                div { class: "h-3 bg-muted rounded w-1/2" }
            }
        }
    }
}

#[component]
fn BadgesEmptyState(
    #[props(into)] title: String,
    #[props(into)] subtitle: String,
    cta: Option<Element>,
) -> Element {
    rsx! {
        div { class: "flex flex-col items-center justify-center py-16 px-6 text-center space-y-3",
            div { class: "w-14 h-14 rounded-full nb-orb-surface flex items-center justify-center text-blue-500",
                AwardIcon { class: "w-7 h-7".to_string() }
            }
            h3 { class: "text-base font-semibold text-foreground", "{title}" }
            p { class: "text-sm text-muted-foreground max-w-sm", "{subtitle}" }
            if let Some(btn) = cta {
                div { class: "pt-1", {btn} }
            }
        }
    }
}
