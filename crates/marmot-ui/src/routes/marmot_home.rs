//! Standalone Marmot / MLS Encrypted Messaging Hub (`/marmot` & desktop
//! hydration for `/marmot/:group_id`).
//!
//! - Uses shared [`ChatListDetailShell`] with prop-memoized `is_active` and
//!   hoisted `use_callback` selection (safe across tab unmount/remount).
//! - Desktop (`md:`+): selecting a group updates in-place selection so list
//!   scroll offset, search query, and active tab never unmount.
//! - Mobile (`< md`): tapping a group navigates to `/marmot/:group_id`.
//! - No redundant `+ New` button in the hub header (the global `+` launcher
//!   maps `/marmot` to `CreateAction::MarmotGroup`, while the empty state
//!   preserves a clear primary CTA to `/marmot/new`).

use std::collections::{HashMap, HashSet};

use dioxus::prelude::*;
use nostrblue_core::hooks::use_stale_guard;
use nostrblue_core::lifecycle::{
    MARMOT_GROUPS, MARMOT_KEY_PACKAGE_REF, MARMOT_OPTED_IN, MARMOT_PENDING_WELCOMES,
    MARMOT_READINESS_STATE, MARMOT_SIGN_IN_ALERTS, UNIFIED_CHAT_INDEX, UNIFIED_CHAT_ROWS,
    marmot_ui_port, row_counts_for_badge,
};
use nostrblue_core::route_paths;
use nostrblue_core::stores::entity_store::EntityStoreExt;
use nostrblue_core::stores::{auth_store, nostr_client, profiles, relay};
use nostrblue_icons::{
    AlertTriangleIcon, CheckIcon, LockIcon, PlusIcon, QrCodeIcon, RefreshIcon, SearchIcon,
    SettingsIcon, ShieldIcon, SpinnerIcon, VolumeXIcon, XIcon,
};
use nostrblue_protocol::marmot_types::{GroupLifecycle, MarmotGroupSummary};
use nostrblue_protocol::messaging_types::{
    ChatFeedType, ChatNotificationMode, UnifiedChatBucket, UnifiedChatId,
};
use nostrblue_shared_ui::MobileMenuAvatarTrigger;
use nostrblue_shared_ui::components::ChatListDetailShell;
use nostrblue_ui::toast::{ToastOptions, consume_toast};

use crate::components::group_avatar::MarmotGroupAvatar;
use crate::components::message_index::{
    format_message_time, format_retention_label, resolve_group_display_title,
};
use crate::components::welcome_card::WelcomeInviteCard;
use crate::routes::marmot_chat::MarmotChatWorkspace;

fn is_narrow_mobile_viewport() -> bool {
    #[cfg(all(feature = "web", target_arch = "wasm32"))]
    {
        web_sys::window()
            .and_then(|w| w.inner_width().ok())
            .and_then(|v| v.as_f64())
            .is_some_and(|w| w < 768.0)
    }
    #[cfg(feature = "mobile_platform")]
    {
        true
    }
    #[cfg(not(any(all(feature = "web", target_arch = "wasm32"), feature = "mobile_platform")))]
    {
        false
    }
}

#[component]
pub fn MarmotHome(#[props(default)] initial_group_id: Option<String>) -> Element {
    let nav = use_navigator();
    let toast = consume_toast();
    let auth = auth_store::AUTH_STATE.read();
    let is_auth = auth.is_authenticated;
    let our_pk = auth.pubkey.clone().unwrap_or_default().to_ascii_lowercase();

    let mut active_tab = use_signal(|| UnifiedChatBucket::Known);
    let mut search_query = use_signal(String::new);
    let mut selected_group_id: Signal<Option<String>> = use_signal(|| initial_group_id.clone());
    let mut syncing = use_signal(|| false);
    let mut enabling_marmot = use_signal(|| false);
    let mut finishing_setup = use_signal(|| false);

    // Hydrate selection when arriving via `/marmot/:group_id` on desktop.
    use_effect(use_reactive(&initial_group_id, move |gid| {
        if gid.is_some() {
            selected_group_id.set(gid);
        }
    }));

    // Auto-initialize Marmot engine and sync on mount ONLY when explicitly opted
    // in (`P0-9`) and already initialized/ready — never firing unsolicited MLS
    // identity proof or KeyPackage signing prompts when opted out.
    let marmot_opted_in = *MARMOT_OPTED_IN.read();
    let readiness_snap = MARMOT_READINESS_STATE.read().clone();
    let sign_in_alerts = MARMOT_SIGN_IN_ALERTS.read().clone();
    let has_signer = *nostr_client::HAS_SIGNER.read();
    let relays_applied = *relay::USER_RELAYS_APPLIED.read();
    let mount_sync_guard = use_stale_guard();
    use_effect(use_reactive(
        (&is_auth, &has_signer, &relays_applied, &marmot_opted_in, &readiness_snap.vault_initialized),
        move |(authed, signer_ready, relays_ready, opted_in, vault_ready)| {
            if !authed || !signer_ready || !relays_ready || !opted_in || !vault_ready {
                return;
            }
            let stamp = mount_sync_guard.bump();
            spawn(async move {
                let Some(port) = marmot_ui_port() else {
                    return;
                };
                if port.ensure_initialized().await.is_ok() {
                    if mount_sync_guard.is_stale(stamp) {
                        return;
                    }
                    let _ = port.sync_welcomes_and_messages().await;
                }
            });
        },
    ));

    // Hoisted selection callback so `MarmotGroupListRow` props memoize cleanly
    // across tab switches. On mobile (< md), push `/marmot/:group_id` so the
    // browser/Android Back button returns cleanly to `/marmot`.
    let has_initial_group = initial_group_id.is_some();
    let on_select_group = use_callback(move |chosen: String| {
        if is_narrow_mobile_viewport() && !has_initial_group {
            let _ = nav.push(route_paths::marmot_group(&chosen));
        } else {
            selected_group_id.set(Some(chosen.clone()));
            if has_initial_group {
                let _ = nav.replace(route_paths::marmot_group(&chosen));
            }
        }
    });

    // Prefetch peer profiles for accepted (non-pending) Marmot groups so row
    // titles and avatars hydrate promptly while preserving zero-fetch privacy
    // on unsolicited pending invitations.
    let prefetch_guard = use_stale_guard();
    let our_pk_for_prefetch = our_pk.clone();
    use_effect(move || {
        let groups_now = MARMOT_GROUPS.read();
        let mut pks: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for g in groups_now.iter() {
            if g.is_device_group || g.pending_confirmation || g.is_removed {
                continue;
            }
            // P0-27: Resolve any ReInit successor lineage head so co-members of
            // a group whose successor is still awaiting confirmation are never prefetched.
            let mut cur = g.mls_group_id_hex.to_ascii_lowercase();
            let mut visited = HashSet::new();
            let mut lineage_unaccepted = false;
            while visited.insert(cur.clone()) {
                let Some(node) = groups_now
                    .iter()
                    .find(|cand| cand.mls_group_id_hex.eq_ignore_ascii_case(&cur))
                else {
                    break;
                };
                if node.pending_confirmation || node.is_removed {
                    lineage_unaccepted = true;
                    break;
                }
                match node
                    .reinit_successor_group_id_hex
                    .as_deref()
                    .filter(|s| !s.is_empty())
                {
                    Some(next) => cur = next.to_ascii_lowercase(),
                    None => break,
                }
            }
            if lineage_unaccepted {
                continue;
            }
            for member in &g.members {
                let lower = member.to_ascii_lowercase();
                if lower != our_pk_for_prefetch && seen.insert(lower.clone()) {
                    pks.push(lower);
                }
            }
        }
        drop(groups_now);
        if pks.is_empty() {
            return;
        }
        let stamp = prefetch_guard.bump();
        spawn(async move {
            let _ = stamp;
            profiles::prefetch_profiles(pks).await;
        });
    });

    let groups_by_id: HashMap<String, MarmotGroupSummary> = MARMOT_GROUPS
        .read()
        .iter()
        .map(|g| (g.mls_group_id_hex.to_ascii_lowercase(), g.clone()))
        .collect();
    let welcomes = MARMOT_PENDING_WELCOMES.read().clone();

    // Memoize tab counts, total unread & filtered visible group IDs so unrelated
    // signal updates never rescan `UNIFIED_CHAT_INDEX` on every render.
    let list_view = use_memo(move || {
        let welcomes_len = MARMOT_PENDING_WELCOMES.read().len();
        let index = UNIFIED_CHAT_INDEX.read();
        let rows_store = UNIFIED_CHAT_ROWS.resolve();
        let query_lower = search_query.read().trim().to_ascii_lowercase();
        let current_tab = *active_tab.read();

        let mut known_count = 0usize;
        let mut requests_count = welcomes_len;
        let mut archived_count = 0usize;
        let mut total_unread = 0u32;
        let mut visible_group_ids: Vec<String> = Vec::new();

        for entry in index.iter() {
            if entry.protocol != ChatFeedType::Marmot {
                continue;
            }
            let UnifiedChatId::Marmot(ref gid) = entry.id else {
                continue;
            };
            if gid.starts_with("welcome:") {
                continue;
            }
            let row_opt = rows_store.get_tracked(&entry.id);
            if let Some(ref r) = row_opt {
                total_unread = total_unread.saturating_add(row_counts_for_badge(r));
            }
            match entry.bucket {
                UnifiedChatBucket::Known => known_count += 1,
                UnifiedChatBucket::Requests => requests_count += 1,
                UnifiedChatBucket::Archived => archived_count += 1,
            }
            if entry.bucket != current_tab {
                continue;
            }
            if !query_lower.is_empty() {
                let matches_query = row_opt.as_ref().is_some_and(|r| {
                    r.title.to_ascii_lowercase().contains(&query_lower)
                        || r.preview.to_ascii_lowercase().contains(&query_lower)
                });
                if !matches_query {
                    continue;
                }
            }
            visible_group_ids.push(gid.to_ascii_lowercase());
        }
        (
            known_count,
            requests_count,
            archived_count,
            total_unread,
            visible_group_ids,
        )
    });

    let (known_count, requests_count, archived_count, total_unread, visible_group_ids) =
        list_view.read().clone();
    let current_tab = *active_tab.read();

    let selected = selected_group_id.read().clone();
    let kp_ready = MARMOT_KEY_PACKAGE_REF.read().is_some();

    let header = rsx! {
        header { class: "sticky top-0 z-20 h-[calc(52px+var(--safe-area-top))] lg:h-[52px] pt-safe-top lg:pt-0 px-3 sm:px-4 bg-background/85 backdrop-blur-md border-b border-border/70 flex items-center justify-between gap-2",
            div { class: "flex items-center gap-2.5 min-w-0",
                div { class: "md:hidden shrink-0",
                    MobileMenuAvatarTrigger {}
                }
                div { class: "w-7 h-7 rounded-lg bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 flex items-center justify-center shrink-0",
                    LockIcon { class: "w-4 h-4".to_string() }
                }
                div { class: "min-w-0",
                    h1 { class: "text-base font-bold tracking-tight text-foreground truncate",
                        "Marmot"
                    }
                }
                if kp_ready {
                    span { class: "hidden sm:inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 text-[10px] font-semibold",
                        ShieldIcon { class: "w-3 h-3".to_string() }
                        "PQ Ready"
                    }
                }
            }
            div { class: "flex items-center gap-1.5 shrink-0",
                if is_auth {
                    if total_unread > 0 {
                        button {
                            r#type: "button",
                            title: "Mark all encrypted chats read",
                            class: "inline-flex items-center gap-1 px-2 py-1.5 rounded-xl hover:bg-accent text-muted-foreground hover:text-foreground text-[11px] font-medium transition cursor-pointer",
                            onclick: move |_| {
                                if let Some(port) = marmot_ui_port() {
                                    port.mark_all_groups_read();
                                    toast.info("Marked all encrypted chats read".to_string(), ToastOptions::new());
                                }
                            },
                            CheckIcon { class: "w-3.5 h-3.5".to_string() }
                            span { class: "hidden sm:inline", "Read all" }
                        }
                    }
                    button {
                        r#type: "button",
                        title: "Sync encrypted chats",
                        disabled: *syncing.read(),
                        class: "p-2 rounded-xl hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer disabled:opacity-50",
                        onclick: move |_| {
                            if *syncing.peek() {
                                return;
                            }
                            syncing.set(true);
                            let toast = toast;
                            spawn(async move {
                                if let Some(port) = marmot_ui_port() {
                                    match port.sync_welcomes_and_messages().await {
                                        Ok(n) if n > 0 => toast.success(
                                            format!("Synced {n} encrypted updates"),
                                            ToastOptions::new(),
                                        ),
                                        Ok(_) => toast.info(
                                            "Encrypted chats up to date".to_string(),
                                            ToastOptions::new(),
                                        ),
                                        Err(e) => toast.error(
                                            format!("Sync failed: {e}"),
                                            ToastOptions::new(),
                                        ),
                                    }
                                }
                                syncing.set(false);
                            });
                        },
                        if *syncing.read() {
                            SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                        } else {
                            RefreshIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                    Link {
                        to: route_paths::marmot_devices(),
                        title: "Linked Devices & KeyPackages",
                        class: "p-2 rounded-xl hover:bg-accent text-muted-foreground hover:text-foreground transition",
                        QrCodeIcon { class: "w-4 h-4".to_string() }
                    }
                }
                Link {
                    to: route_paths::settings_messages(),
                    title: "Message Settings",
                    class: "p-2 rounded-xl hover:bg-accent text-muted-foreground hover:text-foreground transition",
                    SettingsIcon { class: "w-4 h-4".to_string() }
                }
            }
        }
    };

    if !is_auth {
        return rsx! {
            div { class: "h-dynamic-screen flex flex-col bg-background",
                {header}
                div { class: "flex-1 flex flex-col items-center justify-center p-6 text-center space-y-3",
                    div { class: "w-14 h-14 rounded-2xl bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 flex items-center justify-center",
                        LockIcon { class: "w-7 h-7".to_string() }
                    }
                    h2 { class: "text-lg font-bold text-foreground", "Sign in for Marmot MLS" }
                    p { class: "text-sm text-muted-foreground max-w-sm",
                        "Sign in to start post-quantum, forward-secret MLS encrypted group and 1:1 chats."
                    }
                }
            }
        };
    }

    if !marmot_opted_in {
        return rsx! {
            div { class: "h-dynamic-screen flex flex-col bg-background",
                {header}
                div { class: "flex-1 flex items-center justify-center p-6",
                    div {
                        class: "max-w-md w-full rounded-2xl border border-border bg-card p-6 space-y-4 text-center",
                        "data-testid": "marmot-opt-in-gate",
                        div { class: "w-14 h-14 mx-auto rounded-2xl bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 flex items-center justify-center",
                            LockIcon { class: "w-7 h-7".to_string() }
                        }
                        div { class: "space-y-1.5",
                            h2 { class: "text-lg font-bold text-foreground",
                                "Enable Marmot Encrypted Chats"
                            }
                            p { class: "text-xs text-muted-foreground leading-relaxed",
                                "Marmot MLS is opt-in so your signer is never prompted unexpectedly. Enabling sets up forward-secret & post-quantum encrypted 1:1 and group chats by signing device identity proofs (kind 450/490), publishing KeyPackages (kind 30443), and ensuring your NIP-65, DM inbox (10050), and Blossom (10063) lists are ready."
                            }
                        }
                        div { class: "flex flex-col sm:flex-row items-center justify-center gap-2 pt-1",
                            button {
                                r#type: "button",
                                "data-testid": "marmot-enable-btn",
                                disabled: *enabling_marmot.read(),
                                class: "w-full sm:w-auto inline-flex items-center justify-center gap-2 px-5 py-2.5 rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 text-sm font-semibold disabled:opacity-50 transition cursor-pointer",
                                onclick: move |_| {
                                    if *enabling_marmot.peek() {
                                        return;
                                    }
                                    enabling_marmot.set(true);
                                    let toast = toast;
                                    spawn(async move {
                                        if let Some(port) = marmot_ui_port() {
                                            match port.enable_marmot_and_setup().await {
                                                Ok(()) => toast.success(
                                                    "Marmot encrypted chats enabled".to_string(),
                                                    ToastOptions::new(),
                                                ),
                                                Err(e) => toast.error(
                                                    format!("Marmot setup incomplete: {e}"),
                                                    ToastOptions::new(),
                                                ),
                                            }
                                        }
                                        enabling_marmot.set(false);
                                    });
                                },
                                if *enabling_marmot.read() {
                                    SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                                    "Enabling Marmot…"
                                } else {
                                    LockIcon { class: "w-4 h-4".to_string() }
                                    "Enable Marmot Encrypted Chats"
                                }
                            }
                            Link {
                                to: route_paths::dms(),
                                class: "w-full sm:w-auto px-4 py-2.5 rounded-xl border border-border hover:bg-accent text-xs font-medium text-foreground transition",
                                "Back to /dms"
                            }
                        }
                        p { class: "text-[11px] text-muted-foreground",
                            "You can turn Marmot off anytime in Settings → Messages."
                        }
                    }
                }
            }
        };
    }

    let setup_banner = if readiness_snap.checked && readiness_snap.needs_setup_action {
        let missing_summary = readiness_snap.missing_items.join(", ");
        Some(rsx! {
            div { class: "mx-3 mt-2 p-3 rounded-xl border border-amber-500/30 bg-amber-500/10 flex flex-wrap items-center justify-between gap-2 text-xs",
                div { class: "space-y-0.5 min-w-0 flex-1",
                    p { class: "font-semibold text-foreground", "Finish Marmot Setup" }
                    p { class: "text-[11px] text-muted-foreground",
                        "Missing prerequisites: {missing_summary}"
                    }
                }
                button {
                    r#type: "button",
                    disabled: *finishing_setup.read(),
                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-semibold disabled:opacity-50 cursor-pointer shrink-0",
                    onclick: move |_| {
                        if *finishing_setup.peek() {
                            return;
                        }
                        finishing_setup.set(true);
                        let toast = toast;
                        spawn(async move {
                            if let Some(port) = marmot_ui_port() {
                                match port.finish_marmot_setup().await {
                                    Ok(()) => toast.success(
                                        "Marmot setup complete".to_string(),
                                        ToastOptions::new(),
                                    ),
                                    Err(e) => toast.error(
                                        format!("Setup failed: {e}"),
                                        ToastOptions::new(),
                                    ),
                                }
                            }
                            finishing_setup.set(false);
                        });
                    },
                    if *finishing_setup.read() {
                        SpinnerIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                        "Setting up…"
                    } else {
                        "Complete Setup"
                    }
                }
            }
        })
    } else {
        None
    };

    let list_pane = rsx! {
        div { class: "flex flex-col flex-1 min-h-0",
            if let Some(banner) = setup_banner {
                {banner}
            }
            if !sign_in_alerts.compromise_warnings.is_empty() {
                div { class: "mx-3 mt-2 p-3 rounded-xl border border-destructive/45 bg-destructive/10 flex items-center justify-between gap-2 text-xs",
                    div { class: "flex items-start gap-2 min-w-0",
                        AlertTriangleIcon { class: "w-4 h-4 text-destructive shrink-0 mt-0.5".to_string() }
                        div { class: "min-w-0",
                            p { class: "font-semibold text-destructive",
                                "Account Key Security Warning"
                            }
                            p { class: "text-[11px] text-foreground/85 truncate",
                                "{sign_in_alerts.compromise_warnings[0].detail}"
                            }
                        }
                    }
                    Link {
                        to: route_paths::marmot_devices(),
                        class: "px-2.5 py-1.5 rounded-lg bg-destructive text-destructive-foreground text-[11px] font-semibold shrink-0",
                        "Review"
                    }
                }
            } else if !sign_in_alerts.unrecognized_sign_ins.is_empty() {
                div { class: "mx-3 mt-2 p-2.5 rounded-xl border border-amber-500/35 bg-amber-500/10 flex items-center justify-between gap-2 text-xs",
                    div { class: "flex items-center gap-2 min-w-0",
                        AlertTriangleIcon { class: "w-4 h-4 text-amber-600 dark:text-amber-400 shrink-0".to_string() }
                        span { class: "text-foreground truncate",
                            "{sign_in_alerts.unrecognized_sign_ins.len()} unrecognized sign-in(s) detected"
                        }
                    }
                    Link {
                        to: route_paths::marmot_devices(),
                        class: "px-2.5 py-1 rounded-lg border border-border bg-card hover:bg-accent text-[11px] font-semibold text-foreground shrink-0",
                        "Review"
                    }
                }
            }
            // Search input
            div { class: "p-3 border-b border-border/60 space-y-2.5 shrink-0",
                div { class: "relative",
                    SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                    input {
                        r#type: "search",
                        value: "{search_query}",
                        placeholder: "Search encrypted chats…",
                        class: "w-full pl-9 pr-8 py-2 rounded-xl bg-muted/60 border border-border/70 text-xs text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/40",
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

                // Known | Requests | Archived tabs
                div { class: "grid grid-cols-3 gap-1 p-1 rounded-xl bg-muted/60",
                    for (bucket, label, count) in [
                        (UnifiedChatBucket::Known, "Known", known_count),
                        (UnifiedChatBucket::Requests, "Requests", requests_count),
                        (UnifiedChatBucket::Archived, "Archived", archived_count),
                    ] {
                        {
                            let is_active = current_tab == bucket;
                            rsx! {
                                button {
                                    key: "marmot-tab-{label}",
                                    r#type: "button",
                                    class: if is_active {
                                        "px-2 py-1.5 rounded-lg bg-background text-foreground shadow-xs text-xs font-semibold flex items-center justify-center gap-1.5 transition cursor-pointer"
                                    } else {
                                        "px-2 py-1.5 rounded-lg text-muted-foreground hover:text-foreground text-xs font-medium flex items-center justify-center gap-1.5 transition cursor-pointer"
                                    },
                                    onclick: move |_| active_tab.set(bucket),
                                    span { "{label}" }
                                    if count > 0 {
                                        span { class: "px-1.5 py-0.5 rounded-full bg-primary/12 text-primary text-[10px] font-bold leading-none",
                                            "{count}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Scrollable group / invite list
            div { class: "flex-1 min-h-0 overflow-y-auto divide-y divide-border/50 scrollbar-minimal",
                if current_tab == UnifiedChatBucket::Requests {
                    if welcomes.is_empty() && visible_group_ids.is_empty() {
                        div { class: "p-8 text-center space-y-2",
                            p { class: "text-sm font-medium text-foreground", "No pending invitations" }
                            p { class: "text-xs text-muted-foreground",
                                "Encrypted group invitations from other MDK clients appear here."
                            }
                        }
                    } else {
                        if !welcomes.is_empty() {
                            div { class: "p-3 space-y-2.5",
                                for w in welcomes {
                                    WelcomeInviteCard {
                                        key: "welcome-{w.wrap_event_id}",
                                        welcome: w,
                                        on_accepted: move |gid: String| {
                                            active_tab.set(UnifiedChatBucket::Known);
                                            selected_group_id.set(Some(gid));
                                        },
                                    }
                                }
                            }
                        }
                        for gid in visible_group_ids {
                            {
                                if let Some(group) = groups_by_id.get(&gid).cloned() {
                                    let is_active = selected
                                        .as_deref()
                                        .is_some_and(|s| s.eq_ignore_ascii_case(&gid));
                                    rsx! {
                                        MarmotGroupListRow {
                                            key: "marmot-req-row-{gid}",
                                            group,
                                            our_pubkey_hex: our_pk.clone(),
                                            is_active,
                                            on_select: on_select_group,
                                        }
                                    }
                                } else {
                                    rsx! {}
                                }
                            }
                        }
                    }
                } else if visible_group_ids.is_empty() {
                    div { class: "p-8 text-center space-y-3",
                        div { class: "w-12 h-12 mx-auto rounded-2xl bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 flex items-center justify-center",
                            LockIcon { class: "w-6 h-6".to_string() }
                        }
                        div { class: "space-y-1",
                            p { class: "text-sm font-semibold text-foreground",
                                if current_tab == UnifiedChatBucket::Archived {
                                    "No archived encrypted chats"
                                } else {
                                    "No Marmot chats yet"
                                }
                            }
                            p { class: "text-xs text-muted-foreground",
                                "Start a post-quantum encrypted 1:1 chat or group, or use the + button anywhere."
                            }
                        }
                        if current_tab == UnifiedChatBucket::Known {
                            Link {
                                to: route_paths::marmot_new(),
                                class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:opacity-90 transition",
                                PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                "New Encrypted Chat"
                            }
                        }
                    }
                } else {
                    for gid in visible_group_ids {
                        {
                            if let Some(group) = groups_by_id.get(&gid).cloned() {
                                let is_active = selected
                                    .as_deref()
                                    .is_some_and(|s| s.eq_ignore_ascii_case(&gid));
                                rsx! {
                                    MarmotGroupListRow {
                                        key: "marmot-row-{gid}",
                                        group,
                                        our_pubkey_hex: our_pk.clone(),
                                        is_active,
                                        on_select: on_select_group,
                                    }
                                }
                            } else {
                                rsx! {}
                            }
                        }
                    }
                }
            }
        }
    };

    let detail_key = selected.as_ref().map(|g| format!("marmot:{g}"));
    let detail_pane = match selected {
        Some(gid) => rsx! {
            MarmotChatWorkspace {
                group_id: gid,
                embedded: false,
                on_back: move |_| {
                    selected_group_id.set(None);
                    let _ = nav.replace(route_paths::marmot());
                },
            }
        },
        None => rsx! {},
    };

    let empty_detail = rsx! {
        div { class: "max-w-sm text-center space-y-3",
            div { class: "w-14 h-14 mx-auto rounded-2xl bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 flex items-center justify-center",
                LockIcon { class: "w-7 h-7".to_string() }
            }
            h2 { class: "text-base font-bold text-foreground", "Marmot Encrypted Workspace" }
            p { class: "text-xs text-muted-foreground",
                "Select a conversation on the left or start a new MLS 1:1 or group chat with forward secrecy and post-quantum protection."
            }
            div { class: "flex items-center justify-center gap-2 pt-1",
                Link {
                    to: route_paths::marmot_new(),
                    class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl bg-primary text-primary-foreground text-xs font-semibold hover:opacity-90 transition",
                    PlusIcon { class: "w-3.5 h-3.5".to_string() }
                    "New Encrypted Chat"
                }
                Link {
                    to: route_paths::marmot_devices(),
                    class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl border border-border bg-card hover:bg-accent text-xs font-medium text-foreground transition",
                    QrCodeIcon { class: "w-3.5 h-3.5".to_string() }
                    "Devices"
                }
            }
        }
    };

    rsx! {
        ChatListDetailShell {
            has_selection: detail_key.is_some(),
            detail_key,
            header: Some(header),
            list_pane,
            detail_pane,
            empty_detail: Some(empty_detail),
        }
    }
}

#[component]
fn MarmotGroupListRow(
    group: nostrblue_protocol::marmot_types::MarmotGroupSummary,
    our_pubkey_hex: String,
    is_active: bool,
    on_select: EventHandler<String>,
) -> Element {
    let gid = group.mls_group_id_hex.to_ascii_lowercase();
    let row = UNIFIED_CHAT_ROWS
        .resolve()
        .get_tracked(&UnifiedChatId::Marmot(gid.clone()));
    let title = row
        .as_ref()
        .map(|r| r.title.clone())
        .unwrap_or_else(|| resolve_group_display_title(&group, &our_pubkey_hex));
    let preview = row
        .as_ref()
        .map(|r| {
            if r.has_draft {
                "Draft…".to_string()
            } else {
                r.preview.clone()
            }
        })
        .unwrap_or_else(|| "End-to-end encrypted".to_string());
    let badge_count = row.as_ref().map(row_counts_for_badge).unwrap_or(0);
    let is_pinned = row.as_ref().is_some_and(|r| r.is_pinned);
    let is_muted = row
        .as_ref()
        .is_some_and(|r| r.notification_mode == ChatNotificationMode::Muted);
    let row_time = row
        .as_ref()
        .map(|r| r.last_activity_ts)
        .filter(|&ts| ts > 0)
        .map(format_message_time)
        .unwrap_or_default();
    let gid_click = gid.clone();

    rsx! {
        button {
            r#type: "button",
            class: if is_active {
                "w-full text-left px-3 py-3 flex items-center gap-3 bg-primary/10 transition cursor-pointer"
            } else {
                "w-full text-left px-3 py-3 flex items-center gap-3 hover:bg-accent/55 transition cursor-pointer"
            },
            onclick: move |_| on_select.call(gid_click.clone()),
            MarmotGroupAvatar {
                group: group.clone(),
                our_pubkey_hex: our_pubkey_hex.clone(),
                size_class: "w-10 h-10".to_string(),
            }
            div { class: "min-w-0 flex-1 space-y-0.5",
                div { class: "flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-1.5 min-w-0",
                        span { class: "text-sm font-semibold text-foreground truncate", "{title}" }
                        if group.shows_post_quantum_badge() {
                            span {
                                title: "Post-Quantum MLS (0x0020: MLKEM768-X25519 + ChaCha20-Poly1305 + SHA-384 + ML-DSA-44)",
                                class: "px-1 py-0.2 rounded bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 text-[9px] font-bold shrink-0",
                                "PQ"
                            }
                        }
                        if group.retention_secs > 0 {
                            span {
                                title: "Disappearing messages enabled",
                                class: "px-1 py-0.2 rounded bg-amber-500/12 text-amber-600 dark:text-amber-400 text-[9px] font-semibold shrink-0",
                                "{format_retention_label(group.retention_secs)}"
                            }
                        }
                        if is_muted {
                            span {
                                title: "Muted",
                                class: "text-muted-foreground shrink-0",
                                VolumeXIcon { class: "w-3 h-3".to_string() }
                            }
                        }
                        if is_pinned {
                            span { class: "text-[10px] text-primary shrink-0", "•" }
                        }
                    }
                    div { class: "flex items-center gap-1.5 shrink-0",
                        if !row_time.is_empty() {
                            span { class: "text-[10px] text-muted-foreground", "{row_time}" }
                        }
                        if badge_count > 0 {
                            span { class: "min-w-[18px] h-[18px] px-1 rounded-full bg-primary text-primary-foreground text-[10px] font-bold flex items-center justify-center shrink-0",
                                if badge_count > 99 { "99+" } else { "{badge_count}" }
                            }
                        }
                    }
                }
                div { class: "flex items-center justify-between gap-2",
                    p { class: "text-xs text-muted-foreground truncate",
                        if group.lifecycle == GroupLifecycle::Disbanded {
                            "Disbanded"
                        } else {
                            "{preview}"
                        }
                    }
                }
            }
        }
    }
}
