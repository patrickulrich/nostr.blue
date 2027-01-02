//! BackupConflictGuard Settings UI: mass-drop conflict banners, per-list
//! snapshot timeline, one-click restore (with `ConfirmModal`), and JSON export.

use crate::components::icons::{
    AlertTriangleIcon, CheckCircleIcon, ClockIcon, DownloadIcon, RefreshIcon, ShieldIcon, XIcon,
};
use crate::components::{SettingsSectionCard, SettingsStatusPill, SettingsTone};
use crate::routes::Route;
use crate::stores::auth_store;
use crate::stores::ui::i18n::tr;
use crate::utils::format_relative_time_or;
use dioxus::prelude::*;
use nostrblue_core::stores::list_backup_guard::{
    self, ListConflictAlert, ListSnapshot, GUARDED_LIST_KINDS, LIST_BACKUP_VERSION,
    LIST_CONFLICT_ALERTS,
};
use nostrblue_ui::ConfirmModal;

/// Compact conflict alert banner mounted in Relay Management so users see
/// mass-drop alerts right where they edit relay lists.
#[component]
pub(super) fn ListConflictAlertBanner() -> Element {
    let _version = *LIST_BACKUP_VERSION.read();
    let alerts = LIST_CONFLICT_ALERTS.read().clone();
    let active_pk = auth_store::get_pubkey()
        .and_then(|pk| crate::utils::nips::nip19::normalize_pubkey(&pk).ok())
        .map(|pk| pk.to_ascii_lowercase());

    let visible: Vec<ListConflictAlert> = match active_pk {
        Some(ref pk) => alerts
            .into_iter()
            .filter(|a| a.pubkey.eq_ignore_ascii_case(pk))
            .collect(),
        None => Vec::new(),
    };

    if visible.is_empty() {
        return rsx! {};
    }

    rsx! {
        div { class: "rounded-2xl border border-amber-500/40 bg-amber-500/10 p-4 space-y-2.5",
            div { class: "flex items-center justify-between gap-2 flex-wrap",
                div { class: "flex items-center gap-2 text-amber-800 dark:text-amber-200 font-semibold text-sm",
                    AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                    span { "List Backup Guard detected a sudden drop ({visible.len()})" }
                }
                Link {
                    to: Route::SettingsSystem {},
                    class: "px-3 py-1 rounded-xl bg-amber-700 hover:bg-amber-800 text-white text-xs font-semibold transition",
                    "Review & Restore →"
                }
            }
            div { class: "space-y-1.5",
                for alert in visible {
                    {
                        let kind_name = list_backup_guard::kind_display_name(alert.kind);
                        let alert_id = alert.id.clone();
                        rsx! {
                            div {
                                key: "{alert.id}",
                                class: "flex items-center justify-between gap-2 text-xs text-amber-900 dark:text-amber-100 bg-background/60 rounded-xl px-3 py-2 border border-amber-500/20",
                                span {
                                    "{kind_name} (kind {alert.kind}) dropped from {alert.base_count} → {alert.new_count} items ({alert.source.label()})"
                                }
                                button {
                                    r#type: "button",
                                    title: "Dismiss alert",
                                    class: "p-1 rounded-lg hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer shrink-0",
                                    onclick: move |_| list_backup_guard::dismiss_alert(&alert_id),
                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Full BackupConflictGuard management & restore card rendered in `/settings/system`.
#[component]
pub(super) fn ListBackupGuardSection() -> Element {
    let auth = auth_store::AUTH_STATE.read();
    let _version = *LIST_BACKUP_VERSION.read();
    let all_alerts = LIST_CONFLICT_ALERTS.read().clone();

    let mut selected_kind = use_signal(|| Option::<u16>::None);
    let mut pending_restore = use_signal(|| Option::<ListSnapshot>::None);
    let mut restoring = use_signal(|| false);
    let mut status_msg = use_signal(|| Option::<(bool, String)>::None);

    let active_pk = auth_store::get_pubkey()
        .and_then(|pk| crate::utils::nips::nip19::normalize_pubkey(&pk).ok())
        .map(|pk| pk.to_ascii_lowercase());

    let snapshots: Vec<ListSnapshot> = active_pk
        .as_deref()
        .map(list_backup_guard::list_snapshots_for_account)
        .unwrap_or_default();

    let active_alerts: Vec<ListConflictAlert> = match active_pk.as_deref() {
        Some(pk) => all_alerts
            .into_iter()
            .filter(|a| a.pubkey.eq_ignore_ascii_case(pk))
            .collect(),
        None => Vec::new(),
    };

    let filter_kind = *selected_kind.read();
    let filtered_snapshots: Vec<ListSnapshot> = snapshots
        .iter()
        .filter(|s| filter_kind.is_none_or(|k| s.kind == k))
        .cloned()
        .collect();

    let total_snapshots = snapshots.len();
    let alert_count = active_alerts.len();

    rsx! {
        SettingsSectionCard {
            title: tr("settings.list_backups"),
            description: Some(if auth.is_authenticated {
                "Automatically keeps the last 8 signed snapshots per critical list (Contacts, Mutes, Relays, Bookmarks, DM Inbox, Blossom) and warns if a list shrinks by more than 50%.".to_string()
            } else {
                "Sign in to inspect local list snapshots and restore previous versions.".to_string()
            }),
            protocol_tag: Some("Kinds 3 · 10000–10063".to_string()),
            icon: Some(rsx! { ShieldIcon { class: "w-5 h-5".to_string() } }),
            tone: if alert_count > 0 { SettingsTone::Amber } else { SettingsTone::Emerald },
            header_action: Some(rsx! {
                div { class: "flex items-center gap-2 flex-wrap",
                    if alert_count > 0 {
                        SettingsStatusPill {
                            label: format!("{alert_count} conflict{}", if alert_count == 1 { "" } else { "s" }),
                            tone: SettingsTone::Amber,
                        }
                    } else {
                        SettingsStatusPill {
                            label: format!("{total_snapshots} snapshot{}", if total_snapshots == 1 { "" } else { "s" }),
                            tone: SettingsTone::Neutral,
                        }
                    }
                    if auth.is_authenticated && total_snapshots > 0 {
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                            onclick: move |_| {
                                let Some(pk) = auth_store::get_pubkey()
                                    .and_then(|p| crate::utils::nips::nip19::normalize_pubkey(&p).ok())
                                else {
                                    status_msg.set(Some((false, "Sign in to export list snapshots".to_string())));
                                    return;
                                };
                                match list_backup_guard::export_snapshots_json(&pk) {
                                    Ok(json) => {
                                        let prefix = &pk[..8.min(pk.len())];
                                        let filename = format!(
                                            "nostr-blue-list-backups-{prefix}-{}.json",
                                            crate::platform::timestamp::now_secs()
                                        );
                                        match crate::platform::download::save_file(
                                            &filename,
                                            &json,
                                            "application/json",
                                        ) {
                                            Ok(()) => status_msg.set(Some((
                                                true,
                                                format!("Exported snapshots to {filename}"),
                                            ))),
                                            Err(e) => status_msg.set(Some((false, e))),
                                        }
                                    }
                                    Err(e) => status_msg.set(Some((false, e))),
                                }
                            },
                            DownloadIcon { class: "w-3.5 h-3.5".to_string() }
                            "Export JSON"
                        }
                    }
                }
            }),

            if let Some((ok, ref msg)) = *status_msg.read() {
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

            if !auth.is_authenticated {
                div { class: "py-6 text-center text-xs text-muted-foreground",
                    "Sign in to view your protected list history and conflict alerts."
                }
            } else {
                // Active mass-drop conflict banners
                if !active_alerts.is_empty() {
                    div { class: "space-y-2",
                        for alert in active_alerts {
                            {
                                let kind_name = list_backup_guard::kind_display_name(alert.kind);
                                let alert_id_dismiss = alert.id.clone();
                                let base_id = alert.base_event_id.clone();
                                let pk_lookup = alert.pubkey.clone();
                                let detected_rel = format_relative_time_or(alert.detected_at, "just now");
                                rsx! {
                                    div {
                                        key: "{alert.id}",
                                        class: "p-3.5 rounded-xl border border-amber-500/40 bg-amber-500/10 space-y-2",
                                        div { class: "flex items-start justify-between gap-3 flex-wrap",
                                            div { class: "space-y-0.5 min-w-0 flex-1",
                                                div { class: "flex items-center gap-1.5 text-xs font-semibold text-amber-800 dark:text-amber-200",
                                                    AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                                    span { "Mass drop on {kind_name} (kind {alert.kind})" }
                                                }
                                                p { class: "text-xs text-amber-900/90 dark:text-amber-100/90",
                                                    "Shrank from {alert.base_count} items to {alert.new_count} items ({alert.source.label()} · {detected_rel})."
                                                }
                                            }
                                            div { class: "flex items-center gap-2 shrink-0",
                                                button {
                                                    r#type: "button",
                                                    title: "{tr(\"common.confirm\")}",
                                                    disabled: *restoring.read(),
                                                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl bg-amber-700 hover:bg-amber-800 text-white text-xs font-semibold transition disabled:opacity-50 cursor-pointer",
                                                    onclick: move |_| {
                                                        if let Some(snap) = list_backup_guard::find_snapshot_by_id(&pk_lookup, &base_id) {
                                                            pending_restore.set(Some(snap));
                                                        } else {
                                                            status_msg.set(Some((
                                                                false,
                                                                "Previous snapshot is no longer in the ring buffer".to_string(),
                                                            )));
                                                        }
                                                    },
                                                    RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                                                    "Restore ({alert.base_count} items)"
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "px-2.5 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer",
                                                    onclick: move |_| list_backup_guard::dismiss_alert(&alert_id_dismiss),
                                                    "Dismiss"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Kind filter pills
                div { class: "flex items-center gap-1.5 flex-wrap",
                    button {
                        r#type: "button",
                        class: if filter_kind.is_none() {
                            "px-3 py-1 rounded-xl bg-blue-500/12 text-blue-600 dark:text-blue-400 border border-blue-500/30 text-xs font-semibold transition cursor-pointer"
                        } else {
                            "px-3 py-1 rounded-xl bg-muted/50 text-muted-foreground hover:text-foreground hover:bg-accent border border-transparent text-xs font-medium transition cursor-pointer"
                        },
                        onclick: move |_| selected_kind.set(None),
                        "All ({total_snapshots})"
                    }
                    for kind_u16 in GUARDED_LIST_KINDS {
                        {
                            let count = snapshots.iter().filter(|s| s.kind == kind_u16).count();
                            let is_sel = filter_kind == Some(kind_u16);
                            let label = list_backup_guard::kind_display_name(kind_u16);
                            rsx! {
                                button {
                                    key: "kind-{kind_u16}",
                                    r#type: "button",
                                    class: if is_sel {
                                        "px-3 py-1 rounded-xl bg-blue-500/12 text-blue-600 dark:text-blue-400 border border-blue-500/30 text-xs font-semibold transition cursor-pointer"
                                    } else {
                                        "px-3 py-1 rounded-xl bg-muted/50 text-muted-foreground hover:text-foreground hover:bg-accent border border-transparent text-xs font-medium transition cursor-pointer"
                                    },
                                    onclick: move |_| selected_kind.set(Some(kind_u16)),
                                    "{label} ({count})"
                                }
                            }
                        }
                    }
                }

                // Snapshot timeline
                if filtered_snapshots.is_empty() {
                    div { class: "py-6 rounded-xl bg-muted/35 border border-border/60 text-center space-y-1",
                        p { class: "text-xs font-medium text-foreground", "No archived list snapshots yet" }
                        p { class: "text-[11px] text-muted-foreground",
                            "Snapshots are captured automatically whenever your Contacts, Mute List, Relays, Bookmarks, DM Inbox, or Blossom server lists load or publish."
                        }
                    }
                } else {
                    div { class: "space-y-2 max-h-96 overflow-y-auto pr-1",
                        for snap in filtered_snapshots {
                            {
                                let kind_name = list_backup_guard::kind_display_name(snap.kind);
                                let rel_time = format_relative_time_or(snap.created_at, "just now");
                                let short_id = if snap.event_id.len() >= 12 {
                                    format!("{}…{}", &snap.event_id[..6], &snap.event_id[snap.event_id.len() - 6..])
                                } else {
                                    snap.event_id.clone()
                                };
                                let count_label = if snap.count_complete {
                                    format!("{} item{}", snap.item_count, if snap.item_count == 1 { "" } else { "s" })
                                } else {
                                    format!("{} public + encrypted", snap.item_count)
                                };
                                let snap_for_restore = snap.clone();
                                rsx! {
                                    div {
                                        key: "{snap.event_id}-{snap.kind}",
                                        class: "p-3 rounded-xl bg-muted/35 border border-border/60 flex items-center justify-between gap-3 flex-wrap",
                                        div { class: "min-w-0 flex-1 space-y-1",
                                            div { class: "flex items-center gap-2 flex-wrap",
                                                span { class: "text-xs font-semibold text-foreground", "{kind_name}" }
                                                span { class: "px-1.5 py-0.5 rounded-md bg-background border border-border/60 text-[10px] font-mono text-muted-foreground",
                                                    "kind {snap.kind}"
                                                }
                                                span { class: "px-1.5 py-0.5 rounded-md bg-blue-500/12 text-blue-600 dark:text-blue-400 text-[10px] font-semibold tabular-nums",
                                                    "{count_label}"
                                                }
                                                span { class: "text-[10px] text-muted-foreground",
                                                    "{snap.source.label()}"
                                                }
                                            }
                                            div { class: "flex items-center gap-2.5 text-[11px] text-muted-foreground tabular-nums flex-wrap",
                                                span { class: "inline-flex items-center gap-1",
                                                    ClockIcon { class: "w-3 h-3".to_string() }
                                                    "{rel_time}"
                                                }
                                                span { class: "font-mono", "{short_id}" }
                                            }
                                        }
                                        button {
                                            r#type: "button",
                                            disabled: *restoring.read(),
                                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition disabled:opacity-50 cursor-pointer shrink-0",
                                            onclick: move |_| {
                                                pending_restore.set(Some(snap_for_restore.clone()));
                                            },
                                            RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                                            "Restore"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        if let Some(snap) = pending_restore.read().clone() {
            {
                let kind_name = list_backup_guard::kind_display_name(snap.kind);
                let indexer_note = if matches!(snap.kind, 10002 | 10050) {
                    "\n\nBecause this is a discovery relay list, it will also be re-advertised to your indexer relays."
                } else {
                    ""
                };
                let message = format!(
                    "Re-sign and publish this archived {kind_name} (kind {}) snapshot with {} items using a newer timestamp?{indexer_note}",
                    snap.kind, snap.item_count
                );
                let snap_exec = snap.clone();
                rsx! {
                    ConfirmModal {
                        title: format!("Restore {kind_name}?"),
                        message,
                        confirm_text: Some(if *restoring.read() {
                            "Restoring...".to_string()
                        } else {
                            format!("Restore & {}", tr("common.publish"))
                        }),
                        cancel_text: Some(tr("common.cancel")),
                        destructive: false,
                        busy: *restoring.read(),
                        on_cancel: move |_| {
                            if !*restoring.peek() {
                                pending_restore.set(None);
                            }
                        },
                        on_confirm: move |_| {
                            if *restoring.peek() {
                                return;
                            }
                            let target = snap_exec.clone();
                            restoring.set(true);
                            status_msg.set(None);
                            spawn(async move {
                                match list_backup_guard::restore_list_snapshot(&target).await {
                                    Ok(restored) => {
                                        let name = list_backup_guard::kind_display_name(target.kind);
                                        let id_hex = restored.id.to_hex();
                                        let short = &id_hex[..8.min(id_hex.len())];
                                        status_msg.set(Some((
                                            true,
                                            format!("Restored {name} (event {short}…) and queued for publish."),
                                        )));
                                        pending_restore.set(None);
                                    }
                                    Err(e) => {
                                        status_msg.set(Some((false, format!("Restore failed: {e}"))));
                                    }
                                }
                                restoring.set(false);
                            });
                        },
                    }
                }
            }
        }
    }
}
