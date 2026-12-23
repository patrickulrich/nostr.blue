//! Profile Web-of-Trust transparency badge, explanation sheet, and NIP-56
//! Report User modal.

use crate::components::icons::{
    AlertTriangleIcon, CheckCircleIcon, CloseIcon, ExternalLinkIcon, FlagIcon, ShieldIcon,
    UsersIcon,
};
use crate::components::modal::{DialogDescription, DialogTitle, Modal, ModalSize};
use crate::routes::Route;
use crate::services::brainstorm::PubkeyStatsResponse;
use crate::stores::nostr_client;
use crate::stores::profiles;
use crate::stores::social::wot_store::{self, FollowReport, TrustVerdict};
use crate::utils::format::{format_npub_short, format_relative_time_or};
use dioxus::prelude::*;

/// Compact clickable Web-of-Trust pill rendered in `ProfileHeader`.
/// Hidden on the viewer's own profile and whenever the viewer has no active WoT
/// graph (`TrustVerdict::Inactive`).
#[component]
pub fn ProfileTrustBadge(
    pubkey_hex: String,
    is_own_profile: bool,
    on_open_sheet: EventHandler<()>,
) -> Element {
    if is_own_profile {
        return rsx! {};
    }
    let snapshot = wot_store::get_trust_snapshot_tracked(&pubkey_hex);
    let verdict = snapshot.verdict(wot_store::configured_min_score());
    if !verdict.is_active() {
        return rsx! {};
    }
    let (pill_class, label) = match verdict {
        TrustVerdict::DirectFollow {
            mutual_count, ..
        } => (
            "bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 border-emerald-500/30 hover:bg-emerald-500/20",
            if mutual_count > 0 {
                format!("Direct follow · {mutual_count} mutual")
            } else {
                "Direct follow".to_string()
            },
        ),
        TrustVerdict::SecondHop {
            mutual_count,
            score,
            ..
        } => (
            "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300 border-emerald-500/25 hover:bg-emerald-500/18",
            if mutual_count > 0 {
                format!("In your network · {mutual_count} mutual")
            } else {
                format!("In your network · {score}/100")
            },
        ),
        TrustVerdict::Nip85Trusted { rank } => (
            "bg-sky-500/12 text-sky-700 dark:text-sky-300 border-sky-500/30 hover:bg-sky-500/20",
            format!("Trusted via NIP-85 · Rank {rank}"),
        ),
        TrustVerdict::BelowThreshold { rank } => (
            "bg-muted/80 text-muted-foreground border-border hover:bg-accent",
            format!("Low trust score · Rank {rank}"),
        ),
        TrustVerdict::OutsideNetwork => (
            "bg-muted/80 text-muted-foreground border-border hover:bg-accent",
            "Outside your network".to_string(),
        ),
        TrustVerdict::Inactive | TrustVerdict::SelfUser => return rsx! {},
    };

    rsx! {
        button {
            r#type: "button",
            class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full text-xs font-medium border transition cursor-pointer {pill_class}",
            title: "Inspect Web of Trust signals for this account",
            onclick: move |_| on_open_sheet.call(()),
            ShieldIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
            span { "{label}" }
        }
    }
}

/// Interactive sheet explaining how the active viewer's Web of Trust evaluates
/// this profile: local hop distance, mutual followers, signed NIP-85 assertions,
/// optional ORE stats fallback, and follow-authored NIP-56 reports.
#[component]
pub fn ProfileTrustSheet(
    mut open: Signal<bool>,
    pubkey_hex: String,
    display_name: String,
    ore_stats: Signal<Option<PubkeyStatsResponse>>,
) -> Element {
    let snapshot = wot_store::get_trust_snapshot_tracked(&pubkey_hex);
    let min_score = wot_store::configured_min_score();
    let verdict = snapshot.verdict(min_score);
    let reports: Vec<FollowReport> = wot_store::follow_reports_for_pubkey(&pubkey_hex);
    let ore = ore_stats.read().clone();

    let (headline, detail, accent_class) = match verdict {
        TrustVerdict::SelfUser => (
            "Your account",
            "This is your currently signed-in identity.".to_string(),
            "text-primary bg-primary/10 border-primary/25",
        ),
        TrustVerdict::DirectFollow { mutual_count, .. } => (
            "Direct follow (1st hop)",
            if mutual_count > 0 {
                format!("You follow this account directly, along with {mutual_count} other people you follow.")
            } else {
                "You follow this account directly.".to_string()
            },
            "text-emerald-700 dark:text-emerald-300 bg-emerald-500/10 border-emerald-500/30",
        ),
        TrustVerdict::SecondHop {
            mutual_count,
            score,
            ..
        } => (
            "In your extended network (2nd hop)",
            format!(
                "Followed by {mutual_count} account(s) you follow. Blended local trust score: {score}/100."
            ),
            "text-emerald-700 dark:text-emerald-300 bg-emerald-500/10 border-emerald-500/30",
        ),
        TrustVerdict::Nip85Trusted { rank } => (
            "Trusted via NIP-85 providers",
            format!(
                "Outside your local 2-hop graph, but your configured NIP-85 trust providers score this account {rank}/100 (threshold: {min_score})."
            ),
            "text-sky-700 dark:text-sky-300 bg-sky-500/10 border-sky-500/30",
        ),
        TrustVerdict::BelowThreshold { rank } => (
            "Below your trust threshold",
            format!(
                "NIP-85 providers score this account {rank}/100, below your configured threshold of {min_score}."
            ),
            "text-amber-700 dark:text-amber-300 bg-amber-500/10 border-amber-500/30",
        ),
        TrustVerdict::OutsideNetwork => (
            "Outside your Web of Trust",
            "Neither you nor any account you follow follows this profile, and no trusted NIP-85 provider vouches for it.".to_string(),
            "text-muted-foreground bg-muted/60 border-border",
        ),
        TrustVerdict::Inactive => (
            "Web of Trust inactive",
            "Follow accounts or configure NIP-85 Trusted Providers in Settings to build your personal trust graph.".to_string(),
            "text-muted-foreground bg-muted/60 border-border",
        ),
    };

    let nav = navigator();
    let pk_for_att = pubkey_hex.clone();

    rsx! {
        Modal {
            open,
            size: ModalSize::Md,
            label: "Web of Trust details".to_string(),
            class: "p-5 max-h-[85vh] overflow-y-auto scrollbar-styled".to_string(),
            on_close: Some(EventHandler::new(move |_| open.set(false))),

            div { class: "flex items-start justify-between gap-3 mb-4",
                div { class: "flex items-center gap-2.5 min-w-0",
                    div { class: "w-9 h-9 rounded-full nb-orb-surface flex items-center justify-center shrink-0",
                        ShieldIcon { class: "w-4.5 h-4.5 text-emerald-500".to_string() }
                    }
                    div { class: "min-w-0",
                        DialogTitle { class: "text-base font-bold truncate",
                            "Web of Trust · {display_name}"
                        }
                        DialogDescription { class: "text-xs text-muted-foreground",
                            "Decentralized trust signals from your graph and NIP-85 providers"
                        }
                    }
                }
                button {
                    r#type: "button",
                    class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                    aria_label: "Close",
                    onclick: move |_| open.set(false),
                    CloseIcon { class: "w-4 h-4".to_string() }
                }
            }

            // Verdict callout
            div { class: "rounded-xl border p-3.5 mb-4 {accent_class}",
                div { class: "text-sm font-semibold", "{headline}" }
                p { class: "text-xs mt-1 opacity-90 leading-relaxed", "{detail}" }
            }

            // Local graph breakdown
            div { class: "space-y-3 text-sm",
                div { class: "rounded-xl border border-border bg-card p-3.5 space-y-2",
                    div { class: "flex items-center gap-1.5 text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                        UsersIcon { class: "w-3.5 h-3.5".to_string() }
                        span { "Local Follow Graph" }
                    }
                    div { class: "grid grid-cols-2 gap-2 text-xs",
                        div { class: "p-2 rounded-lg bg-muted/50",
                            div { class: "text-muted-foreground", "Hop distance" }
                            div { class: "font-semibold mt-0.5 text-foreground",
                                match snapshot.distance {
                                    Some(0) => "0 (You)",
                                    Some(1) => "1st hop",
                                    Some(2) => "2nd hop",
                                    _ => "Outside 2-hop",
                                }
                            }
                        }
                        div { class: "p-2 rounded-lg bg-muted/50",
                            div { class: "text-muted-foreground", "Mutual follows" }
                            div { class: "font-semibold mt-0.5 text-foreground",
                                "{snapshot.mutual_count}"
                            }
                        }
                    }
                }

                // NIP-85 Trusted Assertions section
                if let Some(ref nip85) = snapshot.nip85 {
                    div { class: "rounded-xl border border-border bg-card p-3.5 space-y-2",
                        div { class: "flex items-center justify-between gap-2",
                            span { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                                "NIP-85 Trusted Assertions"
                            }
                            span { class: "text-[11px] text-muted-foreground",
                                "{nip85.provider_count} provider(s)"
                            }
                        }
                        div { class: "grid grid-cols-2 gap-2 text-xs",
                            if let Some(rank) = nip85.rank {
                                div { class: "p-2 rounded-lg bg-muted/50",
                                    div { class: "text-muted-foreground", "Provider rank" }
                                    div { class: "font-semibold mt-0.5 text-foreground", "{rank} / 100" }
                                }
                            }
                            if let Some(followers) = nip85.followers {
                                div { class: "p-2 rounded-lg bg-muted/50",
                                    div { class: "text-muted-foreground", "Reported followers" }
                                    div { class: "font-semibold mt-0.5 text-foreground", "{followers}" }
                                }
                            }
                            if let Some(first_seen) = nip85.first_created_at {
                                div { class: "p-2 rounded-lg bg-muted/50",
                                    div { class: "text-muted-foreground", "First activity" }
                                    div { class: "font-semibold mt-0.5 text-foreground",
                                        "{format_relative_time_or(first_seen, \"recently\")}"
                                    }
                                }
                            }
                            if let Some(rc) = nip85.reports_cnt_recd {
                                div { class: "p-2 rounded-lg bg-muted/50",
                                    div { class: "text-muted-foreground", "Reports received" }
                                    div { class: "font-semibold mt-0.5 text-foreground", "{rc}" }
                                }
                            }
                        }
                    }
                } else if let Some(ref stats) = ore {
                    div { class: "rounded-xl border border-border bg-card p-3.5 space-y-2",
                        div { class: "flex items-center justify-between gap-2",
                            span { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                                "Open Rank Stats"
                            }
                            span { class: "text-[11px] text-muted-foreground", "Fallback" }
                        }
                        div { class: "grid grid-cols-2 gap-2 text-xs",
                            div { class: "p-2 rounded-lg bg-muted/50",
                                div { class: "text-muted-foreground", "GrapeRank" }
                                div { class: "font-semibold mt-0.5 text-foreground",
                                    "{(stats.rank * 100.0).round() as u64} / 100"
                                }
                            }
                            div { class: "p-2 rounded-lg bg-muted/50",
                                div { class: "text-muted-foreground", "Followers" }
                                div { class: "font-semibold mt-0.5 text-foreground", "{stats.followers}" }
                            }
                        }
                    }
                }

                // Follow-authored NIP-56 Reports
                if !reports.is_empty() {
                    div { class: "rounded-xl border border-amber-500/35 bg-amber-500/10 p-3.5 space-y-2",
                        div { class: "flex items-center gap-1.5 text-xs font-semibold text-amber-700 dark:text-amber-300",
                            AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                            span { "Reported by {reports.len()} person(s) you follow" }
                        }
                        div { class: "space-y-1.5",
                            for rep in reports.iter().take(6) {
                                {
                                    let name = profiles::get_profile_tracked(&rep.reporter_pubkey)
                                        .as_ref()
                                        .and_then(profiles::display_name_or_name)
                                        .unwrap_or_else(|| format_npub_short(&rep.reporter_pubkey));
                                    rsx! {
                                        div {
                                            key: "{rep.reporter_pubkey}:{rep.report_type}",
                                            class: "flex items-center justify-between text-xs",
                                            span { class: "font-medium text-foreground truncate", "{name}" }
                                            span { class: "px-2 py-0.5 rounded-full bg-amber-500/20 text-amber-800 dark:text-amber-200 capitalize shrink-0",
                                                "{rep.report_type}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Footer links
            div { class: "flex flex-wrap items-center justify-between gap-2 mt-5 pt-3 border-t border-border",
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1.5 text-xs font-medium text-primary hover:underline cursor-pointer",
                    onclick: move |_| {
                        open.set(false);
                        nav.push(Route::Attestations {
                            author: Some(pk_for_att.clone()),
                        });
                    },
                    span { "View Attestations" }
                    ExternalLinkIcon { class: "w-3.5 h-3.5".to_string() }
                }
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1.5 text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer",
                    onclick: move |_| {
                        open.set(false);
                        nav.push(Route::Settings {});
                    },
                    span { "Trust Provider Settings →" }
                }
            }
        }
    }
}

/// NIP-56 Kind-1984 Report User modal for profile actions.
#[component]
pub(crate) fn ReportUserModal(
    mut open: Signal<bool>,
    pubkey_hex: String,
    display_name: String,
) -> Element {
    let mut selected_type = use_signal(|| "spam".to_string());
    let mut details = use_signal(String::new);
    let mut also_block = use_signal(|| false);
    let mut submitting = use_signal(|| false);
    let mut error_msg = use_signal(|| None::<String>);
    let mut success = use_signal(|| false);

    let report_types = [
        ("spam", "Spam"),
        ("impersonation", "Impersonation"),
        ("nudity", "Nudity / NSFW"),
        ("profanity", "Hateful Speech"),
        ("illegal", "Illegal Content"),
        ("malware", "Malware / Scam"),
        ("other", "Other"),
    ];

    let pk_submit = pubkey_hex.clone();

    rsx! {
        Modal {
            open,
            size: ModalSize::Md,
            dismissible: !*submitting.read(),
            label: "Report user".to_string(),
            class: "p-6".to_string(),
            on_close: Some(EventHandler::new(move |_| {
                open.set(false);
                error_msg.set(None);
                success.set(false);
            })),

            div { class: "flex items-center justify-between gap-2 mb-4",
                div { class: "flex items-center gap-2 min-w-0",
                    FlagIcon { class: "w-5 h-5 text-destructive shrink-0".to_string() }
                    DialogTitle { class: "text-lg font-bold truncate",
                        "Report {display_name}"
                    }
                }
                button {
                    r#type: "button",
                    class: "p-1.5 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                    aria_label: "Close",
                    onclick: move |_| open.set(false),
                    CloseIcon { class: "w-4 h-4".to_string() }
                }
            }

            if *success.read() {
                div { class: "p-3.5 rounded-xl bg-emerald-500/10 border border-emerald-500/25 text-emerald-700 dark:text-emerald-300 text-sm flex items-center gap-2",
                    CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                    span { "NIP-56 report submitted." }
                }
            } else {
                div { class: "space-y-4",
                    DialogDescription { class: "text-xs text-muted-foreground",
                        "Publishes a signed NIP-56 (kind 1984) report so relays and your followers' Web of Trust can surface it."
                    }
                    div {
                        label { class: "block text-sm font-medium mb-1.5", "Reason" }
                        select {
                            class: "w-full px-3 py-2 bg-background border border-border rounded-lg text-sm focus:outline-hidden focus:ring-2 focus:ring-primary",
                            value: "{selected_type}",
                            onchange: move |e| selected_type.set(e.value()),
                            for (value, label) in report_types {
                                option { value: "{value}", "{label}" }
                            }
                        }
                    }
                    div {
                        label { class: "block text-sm font-medium mb-1.5",
                            "Additional details (optional)"
                        }
                        textarea {
                            class: "w-full px-3 py-2 bg-background border border-border rounded-lg text-sm focus:outline-hidden focus:ring-2 focus:ring-primary resize-none",
                            rows: 3,
                            placeholder: "Describe why you are reporting this account…",
                            value: "{details}",
                            oninput: move |e| details.set(e.value()),
                        }
                    }
                    label { class: "flex items-center gap-2 text-sm text-muted-foreground cursor-pointer select-none",
                        input {
                            r#type: "checkbox",
                            class: "rounded border-border accent-primary",
                            checked: *also_block.read(),
                            onchange: move |e| also_block.set(e.checked()),
                        }
                        "Also block this account"
                    }
                    if let Some(ref err) = *error_msg.read() {
                        p { class: "text-xs text-destructive", "{err}" }
                    }
                    div { class: "flex justify-end gap-2 pt-2",
                        button {
                            r#type: "button",
                            class: "px-4 py-2 text-sm rounded-lg border border-border hover:bg-accent transition cursor-pointer",
                            disabled: *submitting.read(),
                            onclick: move |_| open.set(false),
                            "Cancel"
                        }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 text-sm font-semibold rounded-lg bg-destructive text-destructive-foreground hover:bg-destructive/90 transition disabled:opacity-50 cursor-pointer",
                            disabled: *submitting.read(),
                            onclick: move |_| {
                                let pk = pk_submit.clone();
                                let rtype = selected_type.read().clone();
                                let detail_txt = details.read().trim().to_string();
                                let do_block = *also_block.read();
                                submitting.set(true);
                                error_msg.set(None);
                                spawn(async move {
                                    let opt_details = (!detail_txt.is_empty()).then_some(detail_txt);
                                    match nostr_client::report_user(pk.clone(), rtype, opt_details).await {
                                        Ok(_) => {
                                            if do_block {
                                                let _ = nostr_client::block_user(pk).await;
                                            }
                                            success.set(true);
                                            submitting.set(false);
                                            crate::platform::timer::sleep(std::time::Duration::from_millis(1400)).await;
                                            open.set(false);
                                            success.set(false);
                                        }
                                        Err(e) => {
                                            error_msg.set(Some(format!("Failed to report: {e}")));
                                            submitting.set(false);
                                        }
                                    }
                                });
                            },
                            if *submitting.read() { "Submitting…" } else { "Submit Report" }
                        }
                    }
                }
            }
        }
    }
}
