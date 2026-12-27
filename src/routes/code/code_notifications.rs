//! Code Notifications Page
//!
//! View code-related notifications (issues, PRs, reviews, mentions, comments).
use nostrblue_protocol::CompactSortExt;
use crate::components::code::{CodeAuthorRow, CodeHubShell, CodeHubTab};
use crate::components::wot::wot_author_tier;
use crate::components::{icons, ApiAuthRequiredState};
use crate::hooks::{use_mute_block_cache, use_stale_guard};
use crate::routes::Route;
use crate::services::git_hosting::notifications::{
    fetch_code_notifications, CodeNotification, CodeNotificationType,
};
use crate::stores::social::wot_store;
use crate::stores::{auth_store, code_store::CODE_PREFS, nostr_client};
use crate::utils::format_relative_time_or;
use dioxus::prelude::*;
/// Code notifications page component
#[component]
pub fn CodeNotifications() -> Element {
    let mut notifications = use_signal(Vec::<CodeNotification>::new);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut filter = use_signal(|| None::<CodeNotificationType>);
    let request_gen = use_stale_guard();
    let mut show_muted = use_signal(|| false);
    let mut wot_only = use_signal(|| false);
    let (_, cached_blocked_users, _) = use_mute_block_cache();
    use_effect(move || {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let has_signer = *nostr_client::HAS_SIGNER.read();
        let relays_ready = !has_signer || *nostr_client::USER_RELAYS_APPLIED.read();
        if !client_initialized || !relays_ready {
            return;
        }
        // Track auth pubkey so effect re-runs on account switch
        let auth = auth_store::AUTH_STATE.read();
        let pubkey = auth.pubkey.clone().unwrap_or_default();
        if pubkey.is_empty() {
            return;
        }
        let generation = request_gen.bump();
        notifications.set(Vec::new());
        error.set(None);
        loading.set(true);
        spawn(async move {
            match fetch_code_notifications(50).await {
                Ok(notifs) => {
                    if request_gen.current() != generation {
                        return;
                    }
                    notifications.set(notifs);
                }
                Err(e) => {
                    if request_gen.current() != generation {
                        return;
                    }
                    error.set(Some(e));
                }
            }
            if request_gen.current() == generation {
                loading.set(false);
            }
        });
    });
    if !auth_store::AUTH_STATE.read().is_authenticated {
        return rsx! {
            CodeHubShell { active_tab: CodeHubTab::Notifications,
                ApiAuthRequiredState {
                    description: Some("Connect with your Nostr identity to view your notifications.".to_string()),
                    back_to: Some(Route::CodeHome {}),
                    back_label: "Back to Code".to_string(),
                }
            }
        };
    }

    let current_filter = filter.read().clone();
    let prefs = CODE_PREFS.read().clone();
    let include_muted = *show_muted.read();
    let wot_active = *wot_only.read();
    let blocked = cached_blocked_users.read().clone();
    let my_pk = auth_store::get_pubkey();
    let is_muted_by_prefs = |nt: &CodeNotificationType| -> bool {
        match nt {
            CodeNotificationType::IssueOpened => !prefs.notify_issues,
            CodeNotificationType::PullRequestOpened => !prefs.notify_pull_requests,
            CodeNotificationType::ReviewReceived => !prefs.notify_review_requests,
            _ => false,
        }
    };
    let muted_count = notifications
        .read()
        .iter()
        .filter(|n| is_muted_by_prefs(&n.notification_type))
        .count();
    let mut filtered: Vec<CodeNotification> = notifications
        .read()
        .iter()
        .filter(|n| {
            if let Some(ref set) = blocked
                && set.contains(&n.author_pubkey)
            {
                return false;
            }
            if wot_active
                && wot_store::is_wot_active()
                && !wot_store::is_known_or_trusted(&n.author_pubkey)
            {
                return false;
            }
            let matches_chip = current_filter
                .as_ref()
                .map(|f| &n.notification_type == f)
                .unwrap_or(true);
            if !matches_chip {
                return false;
            }
            if current_filter.is_some() || include_muted {
                true
            } else {
                !is_muted_by_prefs(&n.notification_type)
            }
        })
        .cloned()
        .collect();
    if wot_store::is_wot_active() {
        filtered.sort_compact_by(|a, b| {
            let a_tier = wot_author_tier(&a.author_pubkey, None, my_pk.as_deref());
            let b_tier = wot_author_tier(&b.author_pubkey, None, my_pk.as_deref());
            a_tier
                .cmp(&b_tier)
                .then_with(|| b.created_at.cmp(&a.created_at))
        });
    }
    rsx! {
        CodeHubShell {
            active_tab: CodeHubTab::Notifications,
            wot_only: Some(wot_active),
            on_toggle_wot: Some(EventHandler::new(move |_| {
                wot_only.with_mut(|v| *v = !*v);
            })),
            max_width: "max-w-4xl".to_string(),
            div { class: "space-y-4",
                // Filter chips
                div { class: "flex flex-wrap gap-2",
                    FilterChip {
                        label: "All",
                        active: current_filter.is_none(),
                        onclick: move |_| filter.set(None),
                    }
                    FilterChip {
                        label: "Issues",
                        active: current_filter.as_ref() == Some(&CodeNotificationType::IssueOpened),
                        onclick: move |_| filter.set(Some(CodeNotificationType::IssueOpened)),
                    }
                    FilterChip {
                        label: "PRs",
                        active: current_filter.as_ref() == Some(&CodeNotificationType::PullRequestOpened),
                        onclick: move |_| filter.set(Some(CodeNotificationType::PullRequestOpened)),
                    }
                    FilterChip {
                        label: "Reviews",
                        active: current_filter.as_ref() == Some(&CodeNotificationType::ReviewReceived),
                        onclick: move |_| filter.set(Some(CodeNotificationType::ReviewReceived)),
                    }
                    FilterChip {
                        label: "Mentions",
                        active: current_filter.as_ref() == Some(&CodeNotificationType::Mentioned),
                        onclick: move |_| filter.set(Some(CodeNotificationType::Mentioned)),
                    }
                    FilterChip {
                        label: "Comments",
                        active: current_filter.as_ref() == Some(&CodeNotificationType::CommentAdded),
                        onclick: move |_| filter.set(Some(CodeNotificationType::CommentAdded)),
                    }
                    FilterChip {
                        label: "Status",
                        active: current_filter.as_ref() == Some(&CodeNotificationType::StatusChanged),
                        onclick: move |_| filter.set(Some(CodeNotificationType::StatusChanged)),
                    }
                    if muted_count > 0 && current_filter.is_none() {
                        button {
                            r#type: "button",
                            class: "ml-auto text-xs text-muted-foreground hover:text-foreground underline",
                            onclick: move |_| {
                                let next = !*show_muted.peek();
                                show_muted.set(next);
                            },
                            if include_muted {
                                "Hide muted ({muted_count})"
                            } else {
                                "Show {muted_count} muted by settings"
                            }
                        }
                    }
                }
                if *loading.read() {
                    LoadingSkeleton {}
                } else if let Some(err) = error.read().as_ref() {
                    div { class: "p-4 bg-destructive/10 border border-destructive/20 rounded-lg text-destructive text-sm",
                        "{err}"
                    }
                } else if filtered.is_empty() {
                    EmptyState {}
                } else {
                    div { class: "space-y-2",
                        for notif in filtered.iter() {
                            NotificationCard { key: "{notif.event_id}", notification: notif.clone() }
                        }
                    }
                }
            }
        }
    }
}
#[component]
fn FilterChip(label: &'static str, active: bool, onclick: EventHandler<MouseEvent>) -> Element {
    rsx! {
        button {
            class: if active {
                "px-3 py-1 text-sm rounded-full bg-primary text-primary-foreground font-medium"
            } else {
                "px-3 py-1 text-sm rounded-full bg-muted text-muted-foreground hover:bg-accent transition"
            },
            onclick: move |e| onclick.call(e),
            "{label}"
        }
    }
}
#[component]
fn NotificationCard(notification: CodeNotification) -> Element {
    let (icon_color, icon_bg) = match notification.notification_type {
        CodeNotificationType::IssueOpened => ("text-green-500", "bg-green-500/10"),
        CodeNotificationType::PullRequestOpened => ("text-purple-500", "bg-purple-500/10"),
        CodeNotificationType::ReviewReceived => ("text-blue-500", "bg-blue-500/10"),
        CodeNotificationType::Mentioned => ("text-orange-500", "bg-orange-500/10"),
        CodeNotificationType::StatusChanged => ("text-yellow-500", "bg-yellow-500/10"),
        CodeNotificationType::CommentAdded => ("text-muted-foreground", "bg-muted"),
    };
    let route = match notification.notification_type {
        CodeNotificationType::IssueOpened => Route::AddressViewer {
            address: crate::utils::nips::nip19_urls::note_route_id(&notification.event_id, None),
        },
        CodeNotificationType::PullRequestOpened => Route::AddressViewer {
            address: crate::utils::nips::nip19_urls::note_route_id(&notification.event_id, None),
        },
        CodeNotificationType::ReviewReceived => Route::AddressViewer {
            address: crate::utils::nips::nip19_urls::note_route_id(
                &notification
                    .parent_event_id
                    .clone()
                    .unwrap_or(notification.event_id.clone()),
                None,
            ),
        },
        CodeNotificationType::CommentAdded
        | CodeNotificationType::Mentioned
        | CodeNotificationType::StatusChanged => {
            if let Some(ref parent_id) = notification.parent_event_id {
                Route::AddressViewer {
                    address: crate::utils::nips::nip19_urls::note_route_id(parent_id, None),
                }
            } else {
                Route::AddressViewer {
                    address: crate::utils::nips::nip19_urls::note_route_id(&notification.event_id, None),
                }
            }
        }
    };
    rsx! {
        Link {
            to: route,
            class: "block bg-card border border-border rounded-lg p-4 hover:bg-accent/50 transition",
            div { class: "flex items-start gap-3",
                div { class: "w-8 h-8 rounded-full {icon_bg} flex items-center justify-center shrink-0",
                    match notification.notification_type {
                        CodeNotificationType::IssueOpened => rsx! {
                            icons::InfoCircleIcon { class: format!("w-4 h-4 {icon_color}") }
                        },
                        CodeNotificationType::PullRequestOpened => rsx! {
                            icons::PullRequestIcon { class: format!("w-4 h-4 {icon_color}") }
                        },
                        CodeNotificationType::ReviewReceived => rsx! {
                            icons::FileTextIcon { class: format!("w-4 h-4 {icon_color}") }
                        },
                        CodeNotificationType::Mentioned => rsx! {
                            icons::AtSignIcon { class: format!("w-4 h-4 {icon_color}") }
                        },
                        CodeNotificationType::StatusChanged => rsx! {
                            icons::BoltIcon { class: format!("w-4 h-4 {icon_color}") }
                        },
                        CodeNotificationType::CommentAdded => rsx! {
                            icons::MessageCircleIcon { class: format!("w-4 h-4 {icon_color}") }
                        },
                    }
                }
                div { class: "flex-1 min-w-0",
                    div { class: "flex items-center justify-between gap-2",
                        span { class: "text-xs font-medium text-muted-foreground",
                            "{notification.notification_type}"
                        }
                        span { class: "text-xs text-muted-foreground shrink-0",
                            {format_relative_time_or(notification.created_at, "Unknown")}
                        }
                    }
                    h3 { class: "text-sm font-medium truncate mt-0.5", "{notification.title}" }
                    if !notification.summary.is_empty() {
                        p { class: "text-xs text-muted-foreground truncate mt-0.5",
                            "{notification.summary}"
                        }
                    }
                    div { class: "mt-1.5",
                        CodeAuthorRow {
                            pubkey: notification.author_pubkey.clone(),
                            show_wot_cue: true,
                            avatar_class: "w-4 h-4".to_string(),
                        }
                    }
                }
            }
        }
    }
}
#[component]
fn EmptyState() -> Element {
    rsx! {
        div { class: "text-center py-12",
            div { class: "w-16 h-16 mx-auto mb-4 rounded-full bg-muted flex items-center justify-center",
                crate::components::icons::BellOutlineIcon { class: "w-8 h-8 text-muted-foreground".to_string() }
            }
            h3 { class: "font-semibold text-lg mb-2", "No Notifications" }
            p { class: "text-muted-foreground text-sm",
                "You're all caught up! Notifications will appear here when someone mentions you, opens issues or PRs on your repositories, or leaves reviews."
            }
        }
    }
}
#[component]
fn LoadingSkeleton() -> Element {
    rsx! {
        div { class: "space-y-2 animate-pulse",
            for i in 0..5 {
                div {
                    key: "{i}",
                    class: "bg-card border border-border rounded-lg p-4",
                    div { class: "flex items-start gap-3",
                        div { class: "w-8 h-8 rounded-full bg-muted shrink-0" }
                        div { class: "flex-1 space-y-2",
                            div { class: "h-3 bg-muted rounded w-20" }
                            div { class: "h-4 bg-muted rounded w-3/4" }
                            div { class: "h-3 bg-muted rounded w-1/3" }
                        }
                    }
                }
            }
        }
    }
}
