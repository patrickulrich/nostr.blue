use crate::components::icons::{
    AlertTriangleIcon, CheckCircleIcon, DownloadIcon, GlobeIcon, RadioIcon, RefreshIcon,
    UploadIcon,
};
use crate::components::{
    SegmentedChoice, SettingsSectionCard, SettingsSegmentedRow, SettingsStatusPill,
    SettingsToggleRow, SettingsTone,
};
use crate::services::sync::{
    self, LocalRelaySyncReport, RelayMoveReport, UserSyncDirection, USER_SYNC_DIRECTION,
};
use crate::stores::{auth_store, relay, settings_store, sync_store};
use crate::utils::{format_bytes, format_relative_time_or, time::format_relative_time_ex};
use dioxus::prelude::*;
use nostr_sdk::prelude::Timestamp;

#[component]
fn SyncTargetCard(
    title: String,
    direction_badge: String,
    stats: sync_store::SyncTargetStats,
) -> Element {
    let last_ok = stats
        .last_success_at
        .map(|ts| format_relative_time_or(ts, "just now"))
        .unwrap_or_else(|| "Never".to_string());

    rsx! {
        div { class: "rounded-xl border border-border/60 bg-background p-3.5 space-y-1.5",
            div { class: "flex items-center justify-between gap-2 text-xs",
                div { class: "flex items-center gap-1.5 min-w-0",
                    h4 { class: "font-semibold text-foreground truncate", "{title}" }
                    span { class: "px-1.5 py-0.5 rounded-md bg-muted text-[10px] font-medium text-muted-foreground shrink-0",
                        "{direction_badge}"
                    }
                }
                span { class: "text-muted-foreground tabular-nums shrink-0", "{last_ok}" }
            }
            p { class: "text-[11px] text-muted-foreground tabular-nums",
                "Received {stats.received_count} · Sent {stats.sent_count} · Local {stats.local_count} · Remote {stats.remote_count}"
                if stats.send_failure_count > 0 {
                    " · Failed {stats.send_failure_count}"
                }
            }
        }
    }
}

#[component]
pub(super) fn NegentropySyncSection() -> Element {
    let auth = auth_store::AUTH_STATE.read();
    let settings = settings_store::SETTINGS.read().clone();
    let sync_state = sync_store::SYNC_SERVICE_STATE.read().clone();
    let user_direction = *USER_SYNC_DIRECTION.read();

    // Relay Move (A -> B) state
    let mut move_source = use_signal(String::new);
    let mut move_dest = use_signal(String::new);
    let mut move_running = use_signal(|| false);
    let mut move_report = use_signal(|| Option::<RelayMoveReport>::None);
    let mut move_error = use_signal(|| Option::<String>::None);

    // Local Relay Sync state
    let mut local_url = use_signal(|| "ws://127.0.0.1:7777".to_string());
    let mut local_dir = use_signal(|| UserSyncDirection::Both);
    let mut local_running = use_signal(|| false);
    let mut local_report = use_signal(|| Option::<LocalRelaySyncReport>::None);
    let mut local_error = use_signal(|| Option::<String>::None);

    // JSONL Account Backup state
    let mut backup_running = use_signal(|| false);
    let mut backup_status = use_signal(|| Option::<(bool, String)>::None);

    let configured_relays: Vec<String> = relay::USER_RELAY_METADATA
        .read()
        .as_ref()
        .map(|m| m.relays.iter().map(|r| r.url.clone()).collect())
        .unwrap_or_default();

    let is_running = matches!(sync_state.phase, sync_store::SyncPhase::Running);
    let (status_text, status_tone) = match sync_state.phase {
        sync_store::SyncPhase::Idle => ("Idle", SettingsTone::Neutral),
        sync_store::SyncPhase::Waiting => ("Waiting", SettingsTone::Amber),
        sync_store::SyncPhase::Running => ("Running", SettingsTone::Primary),
        sync_store::SyncPhase::Succeeded => ("Healthy", SettingsTone::Emerald),
        sync_store::SyncPhase::Failed => ("Failed", SettingsTone::Destructive),
    };
    let next_run = sync_state
        .next_scheduled_at
        .map(|ts| format_relative_time_ex(Timestamp::from(ts), true, true))
        .unwrap_or_else(|| "Not scheduled".to_string());
    let last_success = sync_state
        .last_success_at
        .map(|ts| format_relative_time_or(ts, "just now"))
        .unwrap_or_else(|| "Never".to_string());
    let last_started = sync_state
        .last_started_at
        .map(|ts| format_relative_time_or(ts, "just now"))
        .unwrap_or_else(|| "Never".to_string());

    let own_dir_badge = match user_direction {
        UserSyncDirection::Down => "Down",
        UserSyncDirection::Both => "Both",
        UserSyncDirection::Up => "Up",
    };

    rsx! {
        SettingsSectionCard {
            title: "Negentropy Sync & Data Portability".to_string(),
            description: Some(if auth.is_authenticated {
                "Reconcile feeds and your own signed events via NIP-77, move history between relays, sync with a local loopback relay, or export an RFC-8259 JSONL archive.".to_string()
            } else {
                "Sign in to enable background NIP-77 reconciliation, Relay Move, Local Relay Sync, and JSONL backup.".to_string()
            }),
            protocol_tag: Some("NIP-77 · JSONL".to_string()),
            icon: Some(rsx! {
                RefreshIcon {
                    class: if is_running {
                        "w-5 h-5 animate-spin".to_string()
                    } else {
                        "w-5 h-5".to_string()
                    },
                }
            }),
            tone: SettingsTone::Primary,
            header_action: Some(rsx! {
                div { class: "flex items-center gap-2",
                    SettingsStatusPill {
                        label: status_text.to_string(),
                        tone: status_tone,
                    }
                    if auth.is_authenticated {
                        button {
                            r#type: "button",
                            disabled: is_running,
                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition disabled:opacity-45 cursor-pointer",
                            onclick: move |_| {
                                sync::trigger_manual_sync();
                            },
                            RefreshIcon {
                                class: if is_running {
                                    "w-3.5 h-3.5 animate-spin".to_string()
                                } else {
                                    "w-3.5 h-3.5".to_string()
                                },
                            }
                            if is_running { "Syncing..." } else { "Sync Now" }
                        }
                    }
                }
            }),

            SettingsToggleRow {
                title: "Enable background Negentropy sync".to_string(),
                description: Some("Keep local database caches up to date with minimal bandwidth.".to_string()),
                checked: settings.enable_negentropy_sync,
                disabled: !auth.is_authenticated,
                on_change: move |enabled| {
                    spawn(async move {
                        settings_store::update_negentropy_sync_enabled(enabled).await;
                    });
                },
            }

            SettingsSegmentedRow {
                title: "Own Events Sync Direction".to_string(),
                description: Some("Controls Relay List, Own Identity, and Own Content reconciliation. Third-party targets (Following Feed, Profiles, Notifications) always stay Download Only, and NIP-70 protected events are never uploaded.".to_string()),
                options: vec![
                    SegmentedChoice::new("down", "Down"),
                    SegmentedChoice::new("both", "Both (Bidirectional)"),
                    SegmentedChoice::new("up", "Up (Push Missing)"),
                ],
                selected: user_direction.as_str().to_string(),
                disabled: !auth.is_authenticated,
                on_select: move |val: String| {
                    sync::set_user_sync_direction(UserSyncDirection::from_str_lossy(&val));
                },
            }

            div { class: "flex items-center justify-between gap-3 flex-wrap p-3.5 rounded-xl bg-muted/35 border border-border/60",
                div {
                    div { class: "text-sm font-medium text-foreground", "Sync Interval" }
                    p { class: "text-xs text-muted-foreground", "Minutes between scheduled reconciliation passes (1–1440)." }
                }
                div { class: "flex items-center gap-2",
                    input {
                        class: "w-24 rounded-xl border border-border bg-background px-3 py-1.5 text-sm text-foreground tabular-nums focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                        r#type: "number",
                        min: "1",
                        max: "1440",
                        value: "{settings.negentropy_sync_interval_minutes}",
                        disabled: !auth.is_authenticated,
                        onchange: move |evt| {
                            if let Ok(interval) = evt.value().parse::<u32>() {
                                spawn(async move {
                                    settings_store::update_negentropy_sync_interval_minutes(interval).await;
                                });
                            }
                        },
                    }
                    span { class: "text-xs text-muted-foreground", "min" }
                }
            }

            div { class: "grid gap-3 md:grid-cols-2",
                div { class: "rounded-xl bg-muted/35 border border-border/60 p-3.5 space-y-1.5",
                    div { class: "flex items-center justify-between text-xs",
                        span { class: "font-semibold text-foreground", "Current Status" }
                        span { class: "text-muted-foreground", "{status_text}" }
                    }
                    p { class: "text-xs text-muted-foreground leading-relaxed",
                        {sync_state.waiting_reason.clone().unwrap_or_else(|| "No sync has run yet".to_string())}
                    }
                    if let Some(target) = sync_state.active_target {
                        p { class: "text-[11px] text-muted-foreground",
                            "Active target: "
                            {
                                match target {
                                    sync_store::SyncTarget::FollowingFeed => "Following feed",
                                    sync_store::SyncTarget::RelayList => "Relay list",
                                    sync_store::SyncTarget::OwnIdentity => "Own identity",
                                    sync_store::SyncTarget::OwnContent => "Own content",
                                    sync_store::SyncTarget::FollowedProfiles => "Followed profiles",
                                    sync_store::SyncTarget::Notifications => "Notifications",
                                }
                            }
                        }
                    }
                    if let Some(progress) = sync_state.progress {
                        p { class: "text-[11px] text-muted-foreground tabular-nums",
                            "Progress: {progress.current}/{progress.total}"
                        }
                    }
                }
                div { class: "rounded-xl bg-muted/35 border border-border/60 p-3.5 space-y-1.5 text-xs",
                    div { class: "flex items-center justify-between",
                        span { class: "text-muted-foreground", "Last success" }
                        span { class: "font-medium text-foreground tabular-nums", "{last_success}" }
                    }
                    div { class: "flex items-center justify-between",
                        span { class: "text-muted-foreground", "Last start" }
                        span { class: "font-medium text-foreground tabular-nums", "{last_started}" }
                    }
                    div { class: "flex items-center justify-between",
                        span { class: "text-muted-foreground", "Next run" }
                        span { class: "font-medium text-foreground tabular-nums", "{next_run}" }
                    }
                }
            }

            if let Some(error) = sync_state.last_error.as_ref() {
                div { class: "p-3 rounded-xl bg-destructive/10 border border-destructive/25 text-destructive text-xs flex items-center gap-2",
                    AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                    span { "Last error: {error}" }
                }
            }

            div { class: "grid gap-3 sm:grid-cols-2",
                SyncTargetCard {
                    title: "Following Feed".to_string(),
                    direction_badge: "Down only".to_string(),
                    stats: sync_state.following_feed.clone(),
                }
                SyncTargetCard {
                    title: "Relay List".to_string(),
                    direction_badge: own_dir_badge.to_string(),
                    stats: sync_state.relay_list.clone(),
                }
                SyncTargetCard {
                    title: "Own Identity & Lists".to_string(),
                    direction_badge: own_dir_badge.to_string(),
                    stats: sync_state.own_identity.clone(),
                }
                SyncTargetCard {
                    title: "Own Content (30d)".to_string(),
                    direction_badge: own_dir_badge.to_string(),
                    stats: sync_state.own_content.clone(),
                }
                {
                    #[cfg(feature = "native")]
                    {
                        rsx! {
                            SyncTargetCard {
                                title: "Followed Profiles".to_string(),
                                direction_badge: "Down only".to_string(),
                                stats: sync_state.followed_profiles.clone(),
                            }
                            SyncTargetCard {
                                title: "Notifications (30d)".to_string(),
                                direction_badge: "Down only".to_string(),
                                stats: sync_state.notifications.clone(),
                            }
                        }
                    }
                    #[cfg(not(feature = "native"))]
                    {
                        rsx! {}
                    }
                }
            }

            // ── Relay Move (A -> B) ──
            if auth.is_authenticated {
                div { class: "pt-4 border-t border-border/60 space-y-3",
                    div { class: "flex items-center justify-between gap-2 flex-wrap",
                        div { class: "flex items-center gap-2",
                            RadioIcon { class: "w-4 h-4 text-blue-500 shrink-0".to_string() }
                            div {
                                div { class: "text-sm font-semibold text-foreground", "Relay Move (A → B)" }
                                p { class: "text-xs text-muted-foreground",
                                    "Pull all your authored events from Source Relay A and upload missing non-protected events to Destination Relay B (NIP-77 with automatic fallback)."
                                }
                            }
                        }
                    }
                    if !configured_relays.is_empty() {
                        div { class: "flex items-center gap-1.5 flex-wrap text-[11px]",
                            span { class: "text-muted-foreground", "Quick fill:" }
                            for url in configured_relays.iter().take(5) {
                                {
                                    let u_src = url.clone();
                                    let u_dst = url.clone();
                                    let display = crate::utils::relay::display_relay_url(url);
                                    rsx! {
                                        span {
                                            key: "qf-{url}",
                                            class: "inline-flex items-center rounded-lg border border-border/60 bg-muted/40 overflow-hidden",
                                            button {
                                                r#type: "button",
                                                title: "Use as Source Relay A",
                                                class: "px-2 py-0.5 hover:bg-accent text-foreground cursor-pointer",
                                                onclick: move |_| move_source.set(u_src.clone()),
                                                "A: {display}"
                                            }
                                            button {
                                                r#type: "button",
                                                title: "Use as Destination Relay B",
                                                class: "px-1.5 py-0.5 border-l border-border/60 hover:bg-accent text-blue-600 dark:text-blue-400 font-semibold cursor-pointer",
                                                onclick: move |_| move_dest.set(u_dst.clone()),
                                                "B"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    div { class: "grid gap-2.5 sm:grid-cols-2",
                        input {
                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-foreground font-mono text-xs focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                            r#type: "text",
                            placeholder: "Source Relay A (wss://old-relay.example)",
                            value: "{move_source}",
                            disabled: *move_running.read(),
                            oninput: move |evt| move_source.set(evt.value()),
                        }
                        input {
                            class: "w-full px-3 py-2 rounded-xl border border-border bg-background text-foreground font-mono text-xs focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                            r#type: "text",
                            placeholder: "Destination Relay B (wss://new-relay.example)",
                            value: "{move_dest}",
                            disabled: *move_running.read(),
                            oninput: move |evt| move_dest.set(evt.value()),
                        }
                    }
                    div { class: "flex items-center gap-2 flex-wrap",
                        button {
                            r#type: "button",
                            disabled: *move_running.read() || move_source.read().trim().is_empty() || move_dest.read().trim().is_empty(),
                            class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl bg-blue-600 hover:bg-blue-700 text-white text-xs font-semibold transition disabled:opacity-50 cursor-pointer",
                            onclick: move |_| {
                                if *move_running.peek() {
                                    return;
                                }
                                let src = move_source.peek().clone();
                                let dst = move_dest.peek().clone();
                                move_running.set(true);
                                move_error.set(None);
                                move_report.set(None);
                                spawn(async move {
                                    match sync::move_events_between_relays(&src, &dst).await {
                                        Ok(rep) => move_report.set(Some(rep)),
                                        Err(e) => move_error.set(Some(e)),
                                    }
                                    move_running.set(false);
                                });
                            },
                            UploadIcon { class: "w-3.5 h-3.5".to_string() }
                            if *move_running.read() { "Moving events..." } else { "Move Events (A → B)" }
                        }
                    }
                    if let Some(ref err) = *move_error.read() {
                        div { class: "p-3 rounded-xl bg-destructive/10 border border-destructive/25 text-destructive text-xs flex items-center gap-2",
                            AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { "{err}" }
                        }
                    }
                    if let Some(ref rep) = *move_report.read() {
                        div { class: "p-3.5 rounded-xl bg-emerald-500/10 border border-emerald-500/25 text-xs space-y-1.5",
                            div { class: "flex items-center gap-1.5 font-semibold text-emerald-700 dark:text-emerald-300 flex-wrap",
                                CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                span { "Relay move complete:" }
                                span { class: "font-mono text-[11px] font-normal text-foreground break-all",
                                    "{rep.source_url} → {rep.dest_url}"
                                }
                            }
                            p { class: "text-foreground tabular-nums",
                                "Pulled {rep.pulled_count} ("
                                {if rep.pulled_via_nip77 { "NIP-77" } else { "REQ fallback" }}
                                ") · Eligible local {rep.total_local_eligible} · Uploaded {rep.uploaded_count} ("
                                {if rep.pushed_via_nip77 { "NIP-77" } else { "EVENT batch" }}
                                ") · Failed {rep.failed_count}"
                                if rep.skipped_protected > 0 {
                                    " · Skipped {rep.skipped_protected} NIP-70 protected"
                                }
                            }
                            for note in rep.notes.iter() {
                                p {
                                    key: "{note}",
                                    class: "text-[11px] text-muted-foreground",
                                    "{note}"
                                }
                            }
                        }
                    }
                }

                // ── Local Relay Sync ──
                div { class: "pt-4 border-t border-border/60 space-y-3",
                    div { class: "flex items-center gap-2",
                        GlobeIcon { class: "w-4 h-4 text-violet-500 shrink-0".to_string() }
                        div {
                            div { class: "text-sm font-semibold text-foreground", "Local Relay Sync" }
                            p { class: "text-xs text-muted-foreground",
                                "Sync your authored events on demand with a local loopback relay (ws://127.0.0.1:… or ws://localhost:…)."
                            }
                        }
                    }
                    div { class: "flex items-center gap-2 flex-wrap",
                        input {
                            class: "flex-1 min-w-52 px-3 py-2 rounded-xl border border-border bg-background text-foreground font-mono text-xs focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                            r#type: "text",
                            placeholder: "ws://127.0.0.1:7777",
                            value: "{local_url}",
                            disabled: *local_running.read(),
                            oninput: move |evt| local_url.set(evt.value()),
                        }
                        div { class: "inline-flex p-0.5 rounded-xl bg-muted/60 border border-border/60 gap-0.5",
                            for (label, dir) in [
                                ("Down", UserSyncDirection::Down),
                                ("Both", UserSyncDirection::Both),
                                ("Up", UserSyncDirection::Up),
                            ] {
                                {
                                    let active = *local_dir.read() == dir;
                                    rsx! {
                                        button {
                                            key: "ldir-{label}",
                                            r#type: "button",
                                            class: if active {
                                                "px-2.5 py-1.5 rounded-lg bg-background text-foreground shadow-2xs text-xs font-semibold cursor-pointer"
                                            } else {
                                                "px-2.5 py-1.5 rounded-lg text-muted-foreground hover:text-foreground text-xs font-medium cursor-pointer"
                                            },
                                            onclick: move |_| local_dir.set(dir),
                                            "{label}"
                                        }
                                    }
                                }
                            }
                        }
                        button {
                            r#type: "button",
                            disabled: *local_running.read() || local_url.read().trim().is_empty(),
                            class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground transition disabled:opacity-50 cursor-pointer",
                            onclick: move |_| {
                                if *local_running.peek() {
                                    return;
                                }
                                let url = local_url.peek().clone();
                                let dir = (*local_dir.peek()).to_sdk_direction();
                                local_running.set(true);
                                local_error.set(None);
                                local_report.set(None);
                                spawn(async move {
                                    match sync::sync_with_local_relay(&url, dir).await {
                                        Ok(rep) => local_report.set(Some(rep)),
                                        Err(e) => local_error.set(Some(e)),
                                    }
                                    local_running.set(false);
                                });
                            },
                            RefreshIcon {
                                class: if *local_running.read() {
                                    "w-3.5 h-3.5 animate-spin".to_string()
                                } else {
                                    "w-3.5 h-3.5".to_string()
                                },
                            }
                            if *local_running.read() { "Syncing..." } else { "Sync Local Relay" }
                        }
                    }
                    if let Some(ref err) = *local_error.read() {
                        div { class: "p-3 rounded-xl bg-destructive/10 border border-destructive/25 text-destructive text-xs flex items-center gap-2",
                            AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { "{err}" }
                        }
                    }
                    if let Some(ref rep) = *local_report.read() {
                        div { class: "p-3 rounded-xl bg-emerald-500/10 border border-emerald-500/25 text-xs space-y-1",
                            div { class: "font-semibold text-emerald-700 dark:text-emerald-300",
                                "Local sync finished ({rep.relay_url})"
                            }
                            p { class: "text-foreground tabular-nums",
                                "Mode: "
                                {if rep.used_nip77 { "NIP-77" } else { "REQ/EVENT fallback" }}
                                " · Received {rep.received} · Sent {rep.sent} · Failed {rep.failed}"
                                if rep.skipped_protected > 0 {
                                    " · Skipped {rep.skipped_protected} NIP-70 protected"
                                }
                            }
                            if let Some(ref note) = rep.note {
                                p { class: "text-[11px] text-muted-foreground", "{note}" }
                            }
                        }
                    }
                }

                // ── JSONL Account Backup ──
                div { class: "pt-4 border-t border-border/60 flex items-center justify-between gap-3 flex-wrap",
                    div { class: "space-y-0.5",
                        div { class: "text-sm font-semibold text-foreground", "Account Event Backup (.jsonl)" }
                        p { class: "text-xs text-muted-foreground",
                            "Export all locally cached signed events authored by your account as newline-delimited RFC-8259 JSONL."
                        }
                    }
                    button {
                        r#type: "button",
                        disabled: *backup_running.read(),
                        class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground transition disabled:opacity-50 cursor-pointer shrink-0",
                        onclick: move |_| {
                            if *backup_running.peek() {
                                return;
                            }
                            backup_running.set(true);
                            backup_status.set(None);
                            spawn(async move {
                                match sync::export_account_backup_jsonl().await {
                                    Ok(export) => {
                                        if export.event_count == 0 {
                                            backup_status.set(Some((
                                                false,
                                                "No authored events found in local database yet — run Sync Now first.".to_string(),
                                            )));
                                        } else {
                                            match crate::platform::download::save_file(
                                                &export.filename,
                                                &export.jsonl,
                                                "application/x-ndjson",
                                            ) {
                                                Ok(()) => backup_status.set(Some((
                                                    true,
                                                    format!(
                                                        "Exported {} events ({}) to {}",
                                                        export.event_count,
                                                        format_bytes(export.byte_len),
                                                        export.filename
                                                    ),
                                                ))),
                                                Err(e) => backup_status.set(Some((false, e))),
                                            }
                                        }
                                    }
                                    Err(e) => backup_status.set(Some((false, e))),
                                }
                                backup_running.set(false);
                            });
                        },
                        DownloadIcon { class: "w-3.5 h-3.5".to_string() }
                        if *backup_running.read() { "Exporting..." } else { "Export Account Backup (.jsonl)" }
                    }
                }
                if let Some((ok, ref msg)) = *backup_status.read() {
                    div {
                        class: if ok {
                            "p-3 rounded-xl bg-emerald-500/10 border border-emerald-500/25 text-emerald-700 dark:text-emerald-300 text-xs flex items-center gap-2"
                        } else {
                            "p-3 rounded-xl bg-destructive/10 border border-destructive/25 text-destructive text-xs flex items-center gap-2"
                        },
                        if ok {
                            CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        } else {
                            AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        }
                        span { "{msg}" }
                    }
                }
            }
        }
    }
}
