use crate::components::icons::{
    AlertTriangleIcon, CheckCircleIcon, ChevronDownIcon, ChevronRightIcon, ExternalLinkIcon,
    GlobeIcon, InfoIcon, KeyIcon, LockIcon, MapPinIcon, PlayIcon, PlusIcon, RefreshIcon,
    SettingsIcon, ShieldIcon, TrashIcon, UsersIcon,
};
use crate::components::rtt_badge::RttBadge;
use crate::components::stale_relay_hint::StaleRelayHint;
use crate::components::{SettingsPageHeader, SettingsSectionCard, SettingsStatusPill, SettingsTone};
use crate::hooks::{use_pinned_since, use_relay_subscription};
use crate::routes::{MapQuery, Route};
use crate::services::relay_checkup::{
    self, CheckupStepResult, CheckupStepStatus, RelayCheckupReport, WireDirection,
};
use crate::stores::publish_queue;
use crate::stores::publish_queue::types::QueueEventType;
use crate::stores::{auth_store, nostr_client, relay};
use crate::utils::format::{format_bytes, format_npub_short};
use crate::utils::is_valid_http_url;
use crate::utils::nips::{nip66, nip98};
use crate::utils::relay::{
    build_known_relay_set, decode_relay_route_id, fetch_nip11_body, normalize_known_relay_url,
    relay_http_url,
};
use dioxus::prelude::*;
use nostr::event::EventId;
use nostr::key::PublicKey;
use nostr::nips::nip11::{FeeSchedule, Limitation, RelayInformationDocument};
use nostr::types::RelayUrl;
use nostrblue_protocol::nips::{nip43, nip86};
use nostrblue_protocol::CompactSortExt;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostrblue_ui::use_stale_guard;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq)]
struct RelayDetailData {
    relay_url: String,
    http_url: String,
    info: Option<RelayInformationDocument>,
    stats: Option<nostr_client::RelayDisplayInfo>,
    metadata_error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RelayDetailTab {
    Overview,
    Checkup,
    Members,
    Manage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ManageSubTab {
    Pubkeys,
    Events,
    Kinds,
    Ips,
    RolesClaims,
    Metadata,
}

impl ManageSubTab {
    const ALL: [Self; 6] = [
        Self::Pubkeys,
        Self::Events,
        Self::Kinds,
        Self::Ips,
        Self::RolesClaims,
        Self::Metadata,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Pubkeys => "Pubkeys",
            Self::Events => "Events",
            Self::Kinds => "Kinds",
            Self::Ips => "IPs",
            Self::RolesClaims => "Roles & Claims",
            Self::Metadata => "Metadata",
        }
    }
}

async fn fetch_nip11_document(url: &str) -> Result<RelayInformationDocument, String> {
    let body = fetch_nip11_body(url).await?;
    RelayInformationDocument::from_json(&body)
        .map_err(|e| format!("Failed to parse relay metadata: {e}"))
}

async fn call_nip86_rpc(
    http_url: &str,
    request: &nip86::Nip86Request,
) -> Result<serde_json::Value, String> {
    nip86::execute_rpc(
        http_url,
        request,
        |http_data| async move {
            let auth = nip98::create_auth_header(
                http_data.url.as_str(),
                http_data.method,
                http_data.payload,
            )
            .await?;
            Ok(auth.header)
        },
        |prepared, auth_header| async move {
            let client = crate::platform::http::http_client()?;
            let req = client
                .post(&prepared.url)
                .header("Authorization", auth_header)
                .header("Content-Type", prepared.content_type)
                .header("Accept", prepared.accept)
                .body(prepared.body);
            let response = crate::platform::http::send_with_timeout(req, "NIP-86 RPC").await?;
            let status = response.status().as_u16();
            let text =
                crate::platform::http::read_response_text_bounded(response, 2 * 1024 * 1024)
                    .await?;
            Ok((status, text))
        },
    )
    .await
    .map_err(|e| e.to_string())
}

fn step_status_tone(status: CheckupStepStatus) -> SettingsTone {
    match status {
        CheckupStepStatus::Pass => SettingsTone::Emerald,
        CheckupStepStatus::Warn => SettingsTone::Amber,
        CheckupStepStatus::Fail => SettingsTone::Destructive,
        CheckupStepStatus::Skipped => SettingsTone::Neutral,
    }
}

fn limitation_rows(limitation: &Limitation) -> Vec<(String, String)> {
    let mut rows = Vec::new();

    let mut push_opt = |label: &str, value: Option<String>| {
        if let Some(value) = value {
            rows.push((label.to_string(), value));
        }
    };

    push_opt(
        "Max message length",
        limitation.max_message_length.map(|v| v.to_string()),
    );
    push_opt(
        "Max subscriptions",
        limitation.max_subscriptions.map(|v| v.to_string()),
    );
    push_opt("Max limit", limitation.max_limit.map(|v| v.to_string()));
    push_opt(
        "Max subid length",
        limitation.max_subid_length.map(|v| v.to_string()),
    );
    push_opt(
        "Max event tags",
        limitation.max_event_tags.map(|v| v.to_string()),
    );
    push_opt(
        "Max content length",
        limitation.max_content_length.map(|v| v.to_string()),
    );
    push_opt(
        "Min PoW difficulty",
        limitation.min_pow_difficulty.map(|v| v.to_string()),
    );
    push_opt(
        "Auth required",
        limitation
            .auth_required
            .map(|v| if v { "Yes" } else { "No" }.to_string()),
    );
    push_opt(
        "Payment required",
        limitation
            .payment_required
            .map(|v| if v { "Yes" } else { "No" }.to_string()),
    );
    push_opt(
        "Created_at lower limit",
        limitation
            .created_at_lower_limit
            .map(|v| v.as_secs().to_string()),
    );
    push_opt(
        "Created_at upper limit",
        limitation
            .created_at_upper_limit
            .map(|v| v.as_secs().to_string()),
    );

    rows
}

fn fee_section_rows(fees: &[FeeSchedule]) -> Vec<String> {
    fees.iter()
        .map(|fee| {
            let mut parts = vec![format!("{} {}", fee.amount, fee.unit)];
            if let Some(period) = fee.period {
                parts.push(format!("period {period}"));
            }
            if let Some(kinds) = &fee.kinds
                && !kinds.is_empty()
            {
                let kinds = kinds
                    .iter()
                    .map(|kind| kind.to_string())
                    .collect::<Vec<_>>()
                    .join(", ");
                parts.push(format!("kinds {kinds}"));
            }
            parts.join(" • ")
        })
        .collect()
}

fn retention_rows(_info: &RelayInformationDocument) -> Vec<String> {
    // NIP-11 retention details were removed from the upstream document struct in nostr 0.45.
    Vec::new()
}

/// Shared 3-client Active Relay Health Checkup view used both on `/relay/:id`
/// and inside the quick Checkup modal in `/settings/relays`.
#[component]
pub(crate) fn RelayCheckupPanel(
    relay_url: String,
    #[props(default = false)] auto_run: bool,
) -> Element {
    let guard = use_stale_guard();
    let mut running = use_signal(|| false);
    let mut stage_label = use_signal(String::new);
    let mut live_steps = use_signal(Vec::<CheckupStepResult>::new);
    let mut report = use_signal(|| None::<RelayCheckupReport>);
    let mut show_transcript = use_signal(|| false);
    let mut last_url = use_signal(|| relay_url.clone());

    let mut trigger_checkup = move |target_url: String| {
        let stamp = guard.bump();
        running.set(true);
        stage_label.set("Initializing 3 isolated clients...".to_string());
        live_steps.set(Vec::new());
        report.set(None);
        show_transcript.set(false);
        spawn(async move {
            let result =
                relay_checkup::run_relay_checkup_with_progress(&target_url, |stage, steps| {
                    if guard.is_stale(stamp) {
                        return;
                    }
                    stage_label.set(stage.to_string());
                    live_steps.set(steps.to_vec());
                })
                .await;
            if guard.is_stale(stamp) {
                return;
            }
            live_steps.set(result.steps.clone());
            report.set(Some(result));
            stage_label.set(String::new());
            running.set(false);
        });
    };

    use_effect(use_reactive((&relay_url, &auto_run), move |(next_url, should_auto)| {
        let url_changed = *last_url.peek() != next_url;
        if url_changed {
            last_url.set(next_url.clone());
            guard.bump();
            running.set(false);
            stage_label.set(String::new());
            live_steps.set(Vec::new());
            report.set(None);
            show_transcript.set(false);
        }
        if should_auto && (url_changed || (report.peek().is_none() && !*running.peek())) {
            trigger_checkup(next_url);
        }
    }));

    let is_running = *running.read();
    let current_stage = stage_label.read().clone();
    let current_report = report.read().clone();
    let steps_to_show = current_report
        .as_ref()
        .map(|r| r.steps.clone())
        .unwrap_or_else(|| live_steps.read().clone());
    let summary = current_report.as_ref().map(|r| r.summary());
    let url_for_btn = relay_url.clone();

    rsx! {
        SettingsSectionCard {
            title: "Active Relay Health Checkup".to_string(),
            description: Some(
                "Runs 7 live probes across 3 isolated clients (your account, anonymous, and throwaway stranger) with NIP-40 expiring test events and NIP-09 cleanup."
                    .to_string(),
            ),
            protocol_tag: Some("3-Client Diagnostic".to_string()),
            tone: SettingsTone::Cyan,
            icon: Some(rsx! {
                ShieldIcon { class: "w-5 h-5".to_string() }
            }),
            header_action: Some(rsx! {
                div { class: "flex items-center gap-2",
                    if let Some(ref sum) = summary {
                        SettingsStatusPill {
                            label: format!(
                                "{} · {} pass / {} warn / {} fail",
                                sum.overall.label(),
                                sum.pass_count,
                                sum.warn_count,
                                sum.fail_count
                            ),
                            tone: step_status_tone(sum.overall),
                        }
                    }
                    button {
                        r#type: "button",
                        disabled: is_running,
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-xs font-semibold transition cursor-pointer disabled:opacity-50",
                        onclick: move |_| trigger_checkup(url_for_btn.clone()),
                        if is_running {
                            RefreshIcon { class: "w-3.5 h-3.5 animate-spin".to_string() }
                            "Running..."
                        } else {
                            PlayIcon { class: "w-3.5 h-3.5".to_string() }
                            if current_report.is_some() { "Re-run Checkup" } else { "Run Checkup" }
                        }
                    }
                }
            }),

            if is_running {
                div { class: "rounded-xl border border-blue-500/25 bg-blue-500/10 px-3.5 py-2.5 flex items-center gap-2 text-xs text-blue-600 dark:text-blue-400",
                    RefreshIcon { class: "w-3.5 h-3.5 animate-spin shrink-0".to_string() }
                    span { "{current_stage}" }
                }
            }

            if let Some(ref rep) = current_report {
                div { class: "flex flex-wrap items-center gap-2 text-xs",
                    if let Some(ms) = rep.rtt_ms {
                        span { class: "px-2.5 py-1 rounded-full bg-muted border border-border/60 font-mono text-foreground",
                            "RTT {ms}ms"
                        }
                    }
                    if let Some(ref name) = rep.nip11_name {
                        span { class: "px-2.5 py-1 rounded-full bg-muted border border-border/60 text-foreground",
                            "{name}"
                        }
                    }
                    if !rep.nip11_supported_nips.is_empty() {
                        span { class: "px-2.5 py-1 rounded-full bg-muted border border-border/60 text-muted-foreground",
                            "{rep.nip11_supported_nips.len()} advertised NIPs"
                        }
                    }
                }
            }

            if steps_to_show.is_empty() && !is_running {
                div { class: "rounded-xl bg-muted/40 border border-border/60 p-4 text-xs text-muted-foreground space-y-1",
                    p { class: "font-medium text-foreground", "Ready to inspect {relay_url}" }
                    p {
                        "Tests WebSocket RTT, NIP-11 limits, NIP-40 write/readback across AUTH, stranger kind:1059 inbox delivery (empty content), DM read-privacy isolation, NIP-50 search, and NIP-09 cleanup."
                    }
                }
            } else {
                div { class: "divide-y divide-border/60 rounded-xl border border-border/70 overflow-hidden",
                    for step in steps_to_show.iter() {
                        div {
                            key: "{step.id}",
                            class: "px-4 py-3 bg-background/50 flex items-start justify-between gap-3",
                            div { class: "min-w-0 flex-1 space-y-0.5",
                                div { class: "flex items-center gap-2 flex-wrap",
                                    span { class: "text-xs sm:text-sm font-semibold text-foreground",
                                        "{step.title}"
                                    }
                                    if let Some(ms) = step.latency_ms {
                                        span { class: "text-[11px] font-mono text-muted-foreground tabular-nums",
                                            "{ms}ms"
                                        }
                                    }
                                }
                                p { class: "text-xs text-muted-foreground break-words",
                                    "{step.detail}"
                                }
                            }
                            div { class: "shrink-0",
                                SettingsStatusPill {
                                    label: step.status.label().to_string(),
                                    tone: step_status_tone(step.status),
                                }
                            }
                        }
                    }
                }
            }

            if let Some(ref rep) = current_report {
                if !rep.transcript.is_empty() {
                    div { class: "rounded-xl border border-border/70 overflow-hidden",
                        button {
                            r#type: "button",
                            class: "w-full px-4 py-2.5 bg-muted/40 hover:bg-muted/70 flex items-center justify-between text-xs font-semibold text-foreground transition cursor-pointer",
                            onclick: move |_| {
                                let next = !*show_transcript.peek();
                                show_transcript.set(next);
                            },
                            span { "Wire Transcript ({rep.transcript.len()} frames)" }
                            if *show_transcript.read() {
                                ChevronDownIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                            } else {
                                ChevronRightIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                            }
                        }
                        if *show_transcript.read() {
                            div { class: "max-h-72 overflow-y-auto divide-y divide-border/40 bg-background font-mono text-[11px]",
                                for (idx, entry) in rep.transcript.iter().enumerate() {
                                    {
                                        let dir_cls = match entry.direction {
                                            WireDirection::Out => "text-blue-600 dark:text-blue-400",
                                            WireDirection::In => "text-emerald-600 dark:text-emerald-400",
                                            WireDirection::Info => "text-amber-600 dark:text-amber-400",
                                        };
                                        rsx! {
                                            div {
                                                key: "wt-{idx}",
                                                class: "px-3 py-1.5 flex items-start gap-2",
                                                span { class: "text-muted-foreground shrink-0 uppercase w-16",
                                                    "[{entry.client_label}]"
                                                }
                                                span { class: "font-semibold shrink-0 w-9 {dir_cls}",
                                                    "{entry.direction.badge()}"
                                                }
                                                span { class: "text-foreground break-all flex-1",
                                                    "{entry.summary}"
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
fn Nip43MembersPanel(
    relay_url: String,
    relay_self_pubkey: Option<PublicKey>,
) -> Element {
    let toast = consume_toast();
    let auth = auth_store::AUTH_STATE.read();
    let guard = use_stale_guard();

    let mut loading = use_signal(|| false);
    let mut error_msg = use_signal(|| None::<String>);
    let mut membership = use_signal(|| None::<nip43::RelayMembershipList>);
    let mut roles = use_signal(Vec::<nip43::RelayRoleDefinition>::new);
    let mut claim_input = use_signal(String::new);
    let mut action_busy = use_signal(|| false);

    let mut load_nip43 = move |target_url: String, expected_self: Option<PublicKey>| {
        let stamp = guard.bump();
        loading.set(true);
        error_msg.set(None);
        spawn(async move {
            let Some(expected_pk) = expected_self else {
                if !guard.is_stale(stamp) {
                    membership.set(None);
                    roles.set(Vec::new());
                    loading.set(false);
                }
                return;
            };
            let Some(client) = nostr_client::get_client() else {
                if !guard.is_stale(stamp) {
                    error_msg.set(Some("Nostr client not initialized".to_string()));
                    loading.set(false);
                }
                return;
            };

            let member_events = relay::connection::fetch_events_from_relays(
                &client,
                nip43::membership_list_filter(Some(expected_pk)),
                vec![target_url.clone()],
                Duration::from_secs(6),
            )
            .await;

            let role_events = relay::connection::fetch_events_from_relays(
                &client,
                nip43::role_definitions_filter(Some(expected_pk)),
                vec![target_url],
                Duration::from_secs(6),
            )
            .await;

            if guard.is_stale(stamp) {
                return;
            }

            match member_events {
                Ok(events) => {
                    let mut best: Option<nip43::RelayMembershipList> = None;
                    for ev in events {
                        if let Ok(parsed) = nip43::verify_and_parse_membership_list(&ev, &expected_pk)
                            && best
                                .as_ref()
                                .is_none_or(|cur| parsed.created_at > cur.created_at)
                        {
                            best = Some(parsed);
                        }
                    }
                    membership.set(best);
                }
                Err(e) => {
                    error_msg.set(Some(format!("Failed to load NIP-43 membership list: {e}")));
                }
            }

            if let Ok(events) = role_events {
                let mut by_id: Vec<nip43::RelayRoleDefinition> = Vec::new();
                for ev in events {
                    if let Ok(parsed) = nip43::verify_and_parse_role_definition(&ev, &expected_pk) {
                        if let Some(existing) = by_id.iter_mut().find(|r| r.id == parsed.id) {
                            if parsed.created_at > existing.created_at {
                                *existing = parsed;
                            }
                        } else {
                            by_id.push(parsed);
                        }
                    }
                }
                by_id.sort_compact_by(|a, b| {
                    a.order
                        .unwrap_or(i64::MAX)
                        .cmp(&b.order.unwrap_or(i64::MAX))
                        .then_with(|| a.id.cmp(&b.id))
                });
                roles.set(by_id);
            }
            loading.set(false);
        });
    };

    use_effect(use_reactive(
        (&relay_url, &relay_self_pubkey),
        move |(url, pk)| {
            load_nip43(url, pk);
        },
    ));

    let url_refresh = relay_url.clone();
    let url_join = relay_url.clone();
    let url_leave = relay_url.clone();
    let is_loading = *loading.read();
    let is_busy = *action_busy.read();
    let current_user_pk = auth
        .pubkey
        .as_deref()
        .and_then(|hex| PublicKey::from_hex(hex).ok());
    let is_current_member = current_user_pk.is_some_and(|pk| {
        membership
            .read()
            .as_ref()
            .is_some_and(|m| m.contains_member(&pk))
    });

    rsx! {
        div { class: "space-y-5",
            SettingsSectionCard {
                title: "Relay Membership & Roles".to_string(),
                description: Some(
                    "Verified NIP-43 membership list (kind:13534) and role definitions (kind:33534) signed by this relay's NIP-11 self key."
                        .to_string(),
                ),
                protocol_tag: Some("NIP-43".to_string()),
                tone: SettingsTone::Violet,
                icon: Some(rsx! { UsersIcon { class: "w-5 h-5".to_string() } }),
                header_action: Some(rsx! {
                    button {
                        r#type: "button",
                        disabled: is_loading,
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer disabled:opacity-50",
                        onclick: move |_| load_nip43(url_refresh.clone(), relay_self_pubkey),
                        RefreshIcon {
                            class: if is_loading {
                                "w-3.5 h-3.5 animate-spin".to_string()
                            } else {
                                "w-3.5 h-3.5".to_string()
                            },
                        }
                        "Refresh"
                    }
                }),

                if relay_self_pubkey.is_none() {
                    div { class: "rounded-xl border border-amber-500/30 bg-amber-500/10 p-3.5 text-xs text-amber-700 dark:text-amber-300 flex items-start gap-2",
                        AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                        span {
                            "This relay's NIP-11 document does not publish a `self` signing pubkey, so NIP-43 membership and role events cannot be cryptographically verified."
                        }
                    }
                } else if let Some(ref pk) = relay_self_pubkey {
                    div { class: "flex items-center gap-2 text-xs text-emerald-700 dark:text-emerald-300 bg-emerald-500/10 border border-emerald-500/25 rounded-xl px-3 py-2",
                        CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span { "Verifying against NIP-11 self key: {format_npub_short(&pk.to_hex())}" }
                    }
                }

                if let Some(ref err) = *error_msg.read() {
                    div { class: "rounded-xl border border-destructive/30 bg-destructive/10 p-3 text-xs text-destructive",
                        "{err}"
                    }
                }

                // Join / Leave Controls
                if auth.is_authenticated {
                    div { class: "rounded-xl bg-muted/40 border border-border/60 p-4 space-y-3",
                        div { class: "flex items-center justify-between gap-2 flex-wrap",
                            div {
                                p { class: "text-xs font-semibold text-foreground",
                                    if is_current_member {
                                        "You are a verified member of this relay"
                                    } else {
                                        "Request Relay Membership"
                                    }
                                }
                                p { class: "text-[11px] text-muted-foreground",
                                    "Publishes a NIP-70 protected kind:28934 join or kind:28936 leave request strictly to this relay."
                                }
                            }
                            if is_current_member {
                                SettingsStatusPill {
                                    label: "Member".to_string(),
                                    tone: SettingsTone::Emerald,
                                }
                            }
                        }
                        div { class: "flex flex-col sm:flex-row gap-2",
                            input {
                                r#type: "text",
                                value: "{claim_input}",
                                placeholder: "Optional invite claim code (from NIP-86 createclaim)",
                                class: "flex-1 px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground placeholder:text-muted-foreground focus:outline-none focus:ring-2 focus:ring-blue-500/40",
                                oninput: move |evt| claim_input.set(evt.value()),
                            }
                            button {
                                r#type: "button",
                                disabled: is_busy,
                                class: "px-3.5 py-2 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-xs font-semibold transition cursor-pointer disabled:opacity-50 shrink-0",
                                onclick: move |_| {
                                    let target = url_join.clone();
                                    let claim_val = claim_input.peek().trim().to_string();
                                    let t = toast;
                                    action_busy.set(true);
                                    spawn(async move {
                                        let claim_opt = (!claim_val.is_empty()).then_some(claim_val.as_str());
                                        let builder = nip43::build_join_request(claim_opt, None);
                                        match publish_queue::enqueue_builder_targeted(
                                            builder,
                                            QueueEventType::Other("nip43-join".to_string()),
                                            vec![target],
                                        )
                                        .await
                                        {
                                            Ok(_) => {
                                                claim_input.set(String::new());
                                                t.success(
                                                    "NIP-43 join request (kind:28934) queued for this relay".to_string(),
                                                    ToastOptions::new().duration(Duration::from_secs(3)),
                                                );
                                            }
                                            Err(e) => {
                                                t.error(format!("Join request failed: {e}"), ToastOptions::new());
                                            }
                                        }
                                        action_busy.set(false);
                                    });
                                },
                                "Join (28934)"
                            }
                            button {
                                r#type: "button",
                                disabled: is_busy,
                                class: "px-3.5 py-2 rounded-xl border border-destructive/30 bg-destructive/10 hover:bg-destructive/15 text-destructive text-xs font-semibold transition cursor-pointer disabled:opacity-50 shrink-0",
                                onclick: move |_| {
                                    let target = url_leave.clone();
                                    let t = toast;
                                    action_busy.set(true);
                                    spawn(async move {
                                        let builder = nip43::build_leave_request(None);
                                        match publish_queue::enqueue_builder_targeted(
                                            builder,
                                            QueueEventType::Other("nip43-leave".to_string()),
                                            vec![target],
                                        )
                                        .await
                                        {
                                            Ok(_) => {
                                                t.success(
                                                    "NIP-43 leave request (kind:28936) queued for this relay".to_string(),
                                                    ToastOptions::new().duration(Duration::from_secs(3)),
                                                );
                                            }
                                            Err(e) => {
                                                t.error(format!("Leave request failed: {e}"), ToastOptions::new());
                                            }
                                        }
                                        action_busy.set(false);
                                    });
                                },
                                "Leave (28936)"
                            }
                        }
                    }
                } else {
                    p { class: "text-xs text-muted-foreground",
                        "Sign in to submit NIP-43 join (28934) or leave (28936) requests."
                    }
                }

                // Verified Roles (kind:33534)
                div { class: "space-y-2 pt-2 border-t border-border/60",
                    h3 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                        "Roles ({roles.read().len()})"
                    }
                    if roles.read().is_empty() {
                        p { class: "text-xs text-muted-foreground",
                            "No verified kind:33534 role definitions found on this relay."
                        }
                    } else {
                        div { class: "grid gap-2.5 sm:grid-cols-2",
                            for role in roles.read().iter() {
                                div {
                                    key: "role-{role.id}",
                                    class: "rounded-xl bg-muted/40 border border-border/60 p-3 space-y-1.5",
                                    div { class: "flex items-center justify-between gap-2",
                                        span { class: "text-xs font-semibold text-foreground",
                                            "{role.display_label()}"
                                        }
                                        span { class: "font-mono text-[10px] px-1.5 py-0.5 rounded bg-background border border-border/60 text-muted-foreground",
                                            "{role.id}"
                                        }
                                    }
                                    if let Some(ref desc) = role.description {
                                        p { class: "text-xs text-muted-foreground", "{desc}" }
                                    }
                                    if !role.permissions.is_empty() {
                                        div { class: "flex flex-wrap gap-1",
                                            for perm in role.permissions.iter() {
                                                span {
                                                    key: "perm-{role.id}-{perm}",
                                                    class: "px-1.5 py-0.5 rounded-md bg-blue-500/12 text-blue-600 dark:text-blue-400 text-[10px] font-mono",
                                                    "{perm}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Verified Members (kind:13534)
                div { class: "space-y-2 pt-2 border-t border-border/60",
                    {
                        let count = membership.read().as_ref().map_or(0, |m| m.members.len());
                        rsx! {
                            h3 { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground",
                                "Verified Members ({count})"
                            }
                        }
                    }
                    match membership.read().as_ref() {
                        Some(list) if !list.members.is_empty() => rsx! {
                            div { class: "divide-y divide-border/60 rounded-xl border border-border/60 overflow-hidden max-h-80 overflow-y-auto",
                                for member in list.members.iter() {
                                    {
                                        let hex = member.pubkey.to_hex();
                                        let short = format_npub_short(&hex);
                                        rsx! {
                                            div {
                                                key: "mem-{hex}",
                                                class: "px-3.5 py-2.5 bg-background/60 flex items-center justify-between gap-2 flex-wrap",
                                                Link {
                                                    to: Route::AddressViewer {
                                                        address: crate::utils::nips::nip19_urls::profile_route_id(&hex),
                                                    },
                                                    class: "text-xs font-mono text-blue-600 dark:text-blue-400 hover:underline",
                                                    "{short}"
                                                }
                                                div { class: "flex flex-wrap gap-1",
                                                    for r in member.roles.iter() {
                                                        span {
                                                            key: "mr-{hex}-{r}",
                                                            class: "px-2 py-0.5 rounded-full bg-violet-500/12 text-violet-700 dark:text-violet-300 text-[10px] font-medium",
                                                            "{r}"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        },
                        _ => rsx! {
                            p { class: "text-xs text-muted-foreground",
                                if is_loading {
                                    "Loading verified membership list..."
                                } else {
                                    "No verified kind:13534 membership list published by this relay."
                                }
                            }
                        },
                    }
                }
            }
        }
    }
}

#[component]
fn Nip86ManagePanel(
    relay_url: String,
    http_url: String,
    is_nip11_owner: bool,
) -> Element {
    let toast = consume_toast();
    let guard = use_stale_guard();

    let mut sub_tab = use_signal(|| ManageSubTab::Pubkeys);
    let mut checking_admin = use_signal(|| false);
    let mut capabilities = use_signal(|| None::<nip86::Nip86Capabilities>);
    let mut admin_error = use_signal(|| None::<String>);
    let mut rpc_busy = use_signal(|| false);

    // Data loaded per sub-tab
    let mut banned_pubkeys = use_signal(Vec::<nip86::PubkeyEntry>::new);
    let mut allowed_pubkeys = use_signal(Vec::<nip86::PubkeyEntry>::new);
    let mut admins = use_signal(Vec::<nip86::AdminEntry>::new);
    let mut mod_events = use_signal(Vec::<nip86::EventModerationEntry>::new);
    let mut banned_events = use_signal(Vec::<nip86::EventModerationEntry>::new);
    let mut allowed_events = use_signal(Vec::<nip86::EventModerationEntry>::new);
    let mut allowed_kinds = use_signal(Vec::<u16>::new);
    let mut disallowed_kinds = use_signal(Vec::<u16>::new);
    let mut blocked_ips = use_signal(Vec::<nip86::BlockedIpEntry>::new);
    let mut roles = use_signal(Vec::<nip86::RoleEntry>::new);
    let mut claims = use_signal(Vec::<nip86::ClaimEntry>::new);
    let mut relay_stats = use_signal(|| None::<nip86::RelayStats>);
    let mut created_claim_code = use_signal(|| None::<String>);

    // Form inputs
    let mut pk_input = use_signal(String::new);
    let mut pk_reason = use_signal(String::new);
    let mut event_id_input = use_signal(String::new);
    let mut event_reason = use_signal(String::new);
    let mut kind_input = use_signal(String::new);
    let mut ip_input = use_signal(String::new);
    let mut ip_reason = use_signal(String::new);
    let mut role_id_input = use_signal(String::new);
    let mut role_label_input = use_signal(String::new);
    let mut role_desc_input = use_signal(String::new);
    let mut role_color_input = use_signal(String::new);
    let mut role_order_input = use_signal(String::new);
    let mut assign_pk_input = use_signal(String::new);
    let mut assign_role_input = use_signal(String::new);
    let mut claim_code_input = use_signal(String::new);
    let mut meta_name = use_signal(String::new);
    let mut meta_desc = use_signal(String::new);
    let mut meta_icon = use_signal(String::new);
    let mut meta_banner = use_signal(String::new);

    let mut run_admin_check = move |endpoint: String| {
        let stamp = guard.bump();
        checking_admin.set(true);
        admin_error.set(None);
        spawn(async move {
            match call_nip86_rpc(&endpoint, &nip86::Nip86Request::supported_methods()).await {
                Ok(val) => {
                    if guard.is_stale(stamp) {
                        return;
                    }
                    match nip86::Nip86Capabilities::from_value(&val) {
                        Ok(caps) => {
                            capabilities.set(Some(caps));
                        }
                        Err(e) => {
                            admin_error.set(Some(e.to_string()));
                        }
                    }
                }
                Err(e) => {
                    if !guard.is_stale(stamp) {
                        admin_error.set(Some(e));
                    }
                }
            }
            if !guard.is_stale(stamp) {
                checking_admin.set(false);
            }
        });
    };

    let mut refresh_active_tab = move |endpoint: String, tab: ManageSubTab, caps: nip86::Nip86Capabilities| {
        let stamp = guard.bump();
        rpc_busy.set(true);
        spawn(async move {
            match tab {
                ManageSubTab::Pubkeys => {
                    if caps.supports("listbannedpubkeys")
                        && let Ok(v) = call_nip86_rpc(&endpoint, &nip86::Nip86Request::list_banned_pubkeys()).await
                        && !guard.is_stale(stamp)
                    {
                        banned_pubkeys.set(nip86::parse_pubkey_entries(&v));
                    }
                    if caps.supports("listallowedpubkeys")
                        && let Ok(v) = call_nip86_rpc(&endpoint, &nip86::Nip86Request::list_allowed_pubkeys()).await
                        && !guard.is_stale(stamp)
                    {
                        allowed_pubkeys.set(nip86::parse_pubkey_entries(&v));
                    }
                    if caps.supports("listadmins")
                        && let Ok(v) = call_nip86_rpc(&endpoint, &nip86::Nip86Request::list_admins()).await
                        && !guard.is_stale(stamp)
                    {
                        admins.set(nip86::parse_admins(&v));
                    }
                }
                ManageSubTab::Events => {
                    if caps.supports("listeventsneedingmoderation")
                        && let Ok(v) = call_nip86_rpc(
                            &endpoint,
                            &nip86::Nip86Request::list_events_needing_moderation(),
                        )
                        .await
                        && !guard.is_stale(stamp)
                    {
                        mod_events.set(nip86::parse_event_moderation_entries(&v));
                    }
                    if caps.supports("listbannedevents")
                        && let Ok(v) = call_nip86_rpc(&endpoint, &nip86::Nip86Request::list_banned_events()).await
                        && !guard.is_stale(stamp)
                    {
                        banned_events.set(nip86::parse_event_moderation_entries(&v));
                    }
                    if caps.supports("listallowedevents")
                        && let Ok(v) = call_nip86_rpc(&endpoint, &nip86::Nip86Request::list_allowed_events()).await
                        && !guard.is_stale(stamp)
                    {
                        allowed_events.set(nip86::parse_event_moderation_entries(&v));
                    }
                }
                ManageSubTab::Kinds => {
                    if caps.supports("listallowedkinds")
                        && let Ok(v) = call_nip86_rpc(&endpoint, &nip86::Nip86Request::list_allowed_kinds()).await
                        && !guard.is_stale(stamp)
                    {
                        allowed_kinds.set(nip86::parse_allowed_kinds(&v));
                    }
                    if caps.supports("listdisallowedkinds")
                        && let Ok(v) = call_nip86_rpc(&endpoint, &nip86::Nip86Request::list_disallowed_kinds()).await
                        && !guard.is_stale(stamp)
                    {
                        disallowed_kinds.set(nip86::parse_allowed_kinds(&v));
                    }
                }
                ManageSubTab::Ips => {
                    if caps.supports("listblockedips")
                        && let Ok(v) = call_nip86_rpc(&endpoint, &nip86::Nip86Request::list_blocked_ips()).await
                        && !guard.is_stale(stamp)
                    {
                        blocked_ips.set(nip86::parse_blocked_ips(&v));
                    }
                }
                ManageSubTab::RolesClaims => {
                    if caps.supports("listroles")
                        && let Ok(v) = call_nip86_rpc(&endpoint, &nip86::Nip86Request::list_roles()).await
                        && !guard.is_stale(stamp)
                    {
                        roles.set(nip86::parse_roles(&v));
                    }
                    if caps.supports("listclaims")
                        && let Ok(v) = call_nip86_rpc(&endpoint, &nip86::Nip86Request::list_claims()).await
                        && !guard.is_stale(stamp)
                    {
                        claims.set(nip86::parse_claims(&v));
                    }
                }
                ManageSubTab::Metadata => {
                    if caps.supports("stats")
                        && let Ok(v) = call_nip86_rpc(&endpoint, &nip86::Nip86Request::stats()).await
                        && !guard.is_stale(stamp)
                    {
                        relay_stats.set(Some(nip86::parse_stats(&v)));
                    }
                }
            }
            if !guard.is_stale(stamp) {
                rpc_busy.set(false);
            }
        });
    };

    use_effect(use_reactive((&http_url, &is_nip11_owner), move |(endpoint, owner)| {
        guard.bump();
        capabilities.set(None);
        admin_error.set(None);
        created_claim_code.set(None);
        if owner {
            run_admin_check(endpoint);
        }
    }));

    let caps_opt = capabilities.read().clone();
    let is_checking = *checking_admin.read();
    let is_rpc_busy = *rpc_busy.read();
    let cur_sub = *sub_tab.read();
    let http_for_check = http_url.clone();

    rsx! {
        SettingsSectionCard {
            title: "Relay Management".to_string(),
            description: Some(format!(
                "NIP-86 JSON-RPC admin workbench for {relay_url} authenticated with NIP-98 payload hashes."
            )),
            protocol_tag: Some("NIP-86".to_string()),
            tone: SettingsTone::Amber,
            icon: Some(rsx! { SettingsIcon { class: "w-5 h-5".to_string() } }),
            header_action: Some(rsx! {
                div { class: "flex items-center gap-2",
                    if is_nip11_owner {
                        SettingsStatusPill {
                            label: "NIP-11 Owner".to_string(),
                            tone: SettingsTone::Emerald,
                        }
                    }
                    button {
                        r#type: "button",
                        disabled: is_checking,
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-xs font-semibold transition cursor-pointer disabled:opacity-50",
                        onclick: move |_| run_admin_check(http_for_check.clone()),
                        KeyIcon { class: "w-3.5 h-3.5".to_string() }
                        if is_checking { "Checking..." } else { "Admin Check" }
                    }
                }
            }),

            if let Some(ref err) = *admin_error.read() {
                div { class: "rounded-xl border border-destructive/30 bg-destructive/10 p-3 text-xs text-destructive flex items-start gap-2",
                    AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                    span { "{err}" }
                }
            }

            if let Some(caps) = caps_opt {
                {
                    let http_refresh = http_url.clone();
                    let caps_refresh = caps.clone();
                    let supported_methods_summary = caps.methods.join(", ");
                    let extensions = caps
                        .optional_extensions()
                        .into_iter()
                        .map(str::to_string)
                        .collect::<Vec<_>>();
                    let extensions_summary = extensions.join(", ");
                    rsx! {
                        div { class: "space-y-4",
                            div { class: "flex items-center justify-between gap-2 flex-wrap",
                                div { class: "flex flex-wrap gap-1.5",
                                    for tab in ManageSubTab::ALL {
                                        {
                                            let active = cur_sub == tab;
                                            let http_tab = http_url.clone();
                                            let caps_tab = caps.clone();
                                            let cls = if active {
                                                "px-3 py-1.5 rounded-xl bg-blue-500/12 text-blue-600 dark:text-blue-400 border border-blue-500/25 text-xs font-semibold cursor-pointer"
                                            } else {
                                                "px-3 py-1.5 rounded-xl bg-muted/50 text-muted-foreground hover:text-foreground hover:bg-accent text-xs font-medium cursor-pointer"
                                            };
                                            rsx! {
                                                button {
                                                    key: "{tab.label()}",
                                                    r#type: "button",
                                                    class: "{cls}",
                                                    onclick: move |_| {
                                                        sub_tab.set(tab);
                                                        refresh_active_tab(http_tab.clone(), tab, caps_tab.clone());
                                                    },
                                                    "{tab.label()}"
                                                }
                                            }
                                        }
                                    }
                                }
                                button {
                                    r#type: "button",
                                    disabled: is_rpc_busy,
                                    class: "inline-flex items-center gap-1 px-2.5 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer disabled:opacity-50",
                                    onclick: move |_| refresh_active_tab(http_refresh.clone(), cur_sub, caps_refresh.clone()),
                                    RefreshIcon {
                                        class: if is_rpc_busy {
                                            "w-3.5 h-3.5 animate-spin".to_string()
                                        } else {
                                            "w-3.5 h-3.5".to_string()
                                        },
                                    }
                                    "Load"
                                }
                            }

                            div { class: "text-[11px] text-muted-foreground",
                                "Supported methods ({caps.methods.len()}): {supported_methods_summary}"
                            }

                            // ── Sub-tab 1: Pubkeys ──
                            if cur_sub == ManageSubTab::Pubkeys {
                                {
                                    let can_ban = caps.supports("banpubkey");
                                    let can_allow = caps.supports("allowpubkey");
                                    let can_grant = caps.supports("grantadmin");
                                    let can_revoke = caps.supports("revokeadmin");
                                    let http_ban = http_url.clone();
                                    let http_allow = http_url.clone();
                                    let http_grant = http_url.clone();
                                    let http_revoke = http_url.clone();
                                    let caps_after = caps.clone();
                                    let caps_after2 = caps.clone();
                                    let caps_after3 = caps.clone();
                                    let caps_after4 = caps.clone();
                                    rsx! {
                                        div { class: "space-y-4",
                                            div { class: "rounded-xl bg-muted/40 border border-border/60 p-3.5 space-y-2.5",
                                                p { class: "text-xs font-semibold text-foreground", "Pubkey Access & Admin Control" }
                                                div { class: "grid gap-2 sm:grid-cols-2",
                                                    input {
                                                        r#type: "text",
                                                        value: "{pk_input}",
                                                        placeholder: "npub1... or 64-char hex pubkey",
                                                        class: "px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground placeholder:text-muted-foreground",
                                                        oninput: move |e| pk_input.set(e.value()),
                                                    }
                                                    input {
                                                        r#type: "text",
                                                        value: "{pk_reason}",
                                                        placeholder: "Optional reason",
                                                        class: "px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground placeholder:text-muted-foreground",
                                                        oninput: move |e| pk_reason.set(e.value()),
                                                    }
                                                }
                                                div { class: "flex flex-wrap gap-2",
                                                    if can_ban {
                                                        button {
                                                            r#type: "button",
                                                            disabled: is_rpc_busy,
                                                            class: "px-3 py-1.5 rounded-xl bg-destructive text-white text-xs font-semibold cursor-pointer disabled:opacity-50",
                                                            onclick: move |_| {
                                                                let raw = pk_input.peek().trim().to_string();
                                                                let reason = pk_reason.peek().trim().to_string();
                                                                let ep = http_ban.clone();
                                                                let c = caps_after.clone();
                                                                let t = toast;
                                                                match PublicKey::parse(&raw) {
                                                                    Ok(pk) => {
                                                                        rpc_busy.set(true);
                                                                        spawn(async move {
                                                                            let r = (!reason.is_empty()).then_some(reason.as_str());
                                                                            match call_nip86_rpc(&ep, &nip86::Nip86Request::ban_pubkey(&pk.to_hex(), r)).await {
                                                                                Ok(_) => {
                                                                                    pk_input.set(String::new());
                                                                                    pk_reason.set(String::new());
                                                                                    t.success("Pubkey banned".to_string(), ToastOptions::new().duration(Duration::from_secs(2)));
                                                                                    refresh_active_tab(ep, ManageSubTab::Pubkeys, c);
                                                                                }
                                                                                Err(e) => {
                                                                                    t.error(e, ToastOptions::new());
                                                                                    rpc_busy.set(false);
                                                                                }
                                                                            }
                                                                        });
                                                                    }
                                                                    Err(e) => t.error(format!("Invalid pubkey: {e}"), ToastOptions::new()),
                                                                }
                                                            },
                                                            "Ban Pubkey"
                                                        }
                                                    }
                                                    if can_allow {
                                                        button {
                                                            r#type: "button",
                                                            disabled: is_rpc_busy,
                                                            class: "px-3 py-1.5 rounded-xl bg-emerald-600 hover:bg-emerald-700 text-white text-xs font-semibold cursor-pointer disabled:opacity-50",
                                                            onclick: move |_| {
                                                                let raw = pk_input.peek().trim().to_string();
                                                                let reason = pk_reason.peek().trim().to_string();
                                                                let ep = http_allow.clone();
                                                                let c = caps_after2.clone();
                                                                let t = toast;
                                                                match PublicKey::parse(&raw) {
                                                                    Ok(pk) => {
                                                                        rpc_busy.set(true);
                                                                        spawn(async move {
                                                                            let r = (!reason.is_empty()).then_some(reason.as_str());
                                                                            match call_nip86_rpc(&ep, &nip86::Nip86Request::allow_pubkey(&pk.to_hex(), r)).await {
                                                                                Ok(_) => {
                                                                                    pk_input.set(String::new());
                                                                                    pk_reason.set(String::new());
                                                                                    t.success("Pubkey allowed".to_string(), ToastOptions::new().duration(Duration::from_secs(2)));
                                                                                    refresh_active_tab(ep, ManageSubTab::Pubkeys, c);
                                                                                }
                                                                                Err(e) => {
                                                                                    t.error(e, ToastOptions::new());
                                                                                    rpc_busy.set(false);
                                                                                }
                                                                            }
                                                                        });
                                                                    }
                                                                    Err(e) => t.error(format!("Invalid pubkey: {e}"), ToastOptions::new()),
                                                                }
                                                            },
                                                            "Allow Pubkey"
                                                        }
                                                    }
                                                    if can_grant {
                                                        button {
                                                            r#type: "button",
                                                            disabled: is_rpc_busy,
                                                            class: "px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground cursor-pointer disabled:opacity-50",
                                                            onclick: move |_| {
                                                                let raw = pk_input.peek().trim().to_string();
                                                                let ep = http_grant.clone();
                                                                let c = caps_after3.clone();
                                                                let t = toast;
                                                                match PublicKey::parse(&raw) {
                                                                    Ok(pk) => {
                                                                        rpc_busy.set(true);
                                                                        spawn(async move {
                                                                            match call_nip86_rpc(&ep, &nip86::Nip86Request::grant_admin(&pk.to_hex(), &[])).await {
                                                                                Ok(_) => {
                                                                                    pk_input.set(String::new());
                                                                                    t.success("Admin granted".to_string(), ToastOptions::new().duration(Duration::from_secs(2)));
                                                                                    refresh_active_tab(ep, ManageSubTab::Pubkeys, c);
                                                                                }
                                                                                Err(e) => {
                                                                                    t.error(e, ToastOptions::new());
                                                                                    rpc_busy.set(false);
                                                                                }
                                                                            }
                                                                        });
                                                                    }
                                                                    Err(e) => t.error(format!("Invalid pubkey: {e}"), ToastOptions::new()),
                                                                }
                                                            },
                                                            "Grant Admin"
                                                        }
                                                    }
                                                    if can_revoke {
                                                        button {
                                                            r#type: "button",
                                                            disabled: is_rpc_busy,
                                                            class: "px-3 py-1.5 rounded-xl border border-destructive/30 bg-destructive/10 text-destructive text-xs font-semibold cursor-pointer disabled:opacity-50",
                                                            onclick: move |_| {
                                                                let raw = pk_input.peek().trim().to_string();
                                                                let ep = http_revoke.clone();
                                                                let c = caps_after4.clone();
                                                                let t = toast;
                                                                match PublicKey::parse(&raw) {
                                                                    Ok(pk) => {
                                                                        rpc_busy.set(true);
                                                                        spawn(async move {
                                                                            match call_nip86_rpc(&ep, &nip86::Nip86Request::revoke_admin(&pk.to_hex(), &[])).await {
                                                                                Ok(_) => {
                                                                                    pk_input.set(String::new());
                                                                                    t.success("Admin revoked".to_string(), ToastOptions::new().duration(Duration::from_secs(2)));
                                                                                    refresh_active_tab(ep, ManageSubTab::Pubkeys, c);
                                                                                }
                                                                                Err(e) => {
                                                                                    t.error(e, ToastOptions::new());
                                                                                    rpc_busy.set(false);
                                                                                }
                                                                            }
                                                                        });
                                                                    }
                                                                    Err(e) => t.error(format!("Invalid pubkey: {e}"), ToastOptions::new()),
                                                                }
                                                            },
                                                            "Revoke Admin"
                                                        }
                                                    }
                                                }
                                            }

                                            div { class: "grid gap-3 sm:grid-cols-2",
                                                div { class: "rounded-xl border border-border/60 p-3 space-y-2",
                                                    p { class: "text-xs font-semibold text-foreground",
                                                        "Banned Pubkeys ({banned_pubkeys.read().len()})"
                                                    }
                                                    if banned_pubkeys.read().is_empty() {
                                                        p { class: "text-xs text-muted-foreground", "None loaded (click Load)" }
                                                    } else {
                                                        for entry in banned_pubkeys.read().iter() {
                                                            {
                                                                let pk_unban = entry.pubkey.clone();
                                                                let ep_unban = http_url.clone();
                                                                let c_unban = caps.clone();
                                                                let can_unban = caps.supports("unbanpubkey");
                                                                rsx! {
                                                                    div { key: "bp-{entry.pubkey}", class: "flex items-center justify-between gap-2 text-xs",
                                                                        div { class: "font-mono text-foreground truncate",
                                                                            "{format_npub_short(&entry.pubkey)}"
                                                                            if let Some(ref r) = entry.reason {
                                                                                span { class: "text-muted-foreground font-sans", " — {r}" }
                                                                            }
                                                                        }
                                                                        if can_unban {
                                                                            button {
                                                                                r#type: "button",
                                                                                class: "px-2 py-0.5 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium text-foreground cursor-pointer shrink-0",
                                                                                onclick: move |_| {
                                                                                    let pk = pk_unban.clone();
                                                                                    let ep = ep_unban.clone();
                                                                                    let c = c_unban.clone();
                                                                                    let t = toast;
                                                                                    spawn(async move {
                                                                                        if let Err(e) = call_nip86_rpc(&ep, &nip86::Nip86Request::unban_pubkey(&pk, None)).await {
                                                                                            t.error(e, ToastOptions::new());
                                                                                        } else {
                                                                                            refresh_active_tab(ep, ManageSubTab::Pubkeys, c);
                                                                                        }
                                                                                    });
                                                                                },
                                                                                "Unban"
                                                                            }
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                                div { class: "rounded-xl border border-border/60 p-3 space-y-2",
                                                    p { class: "text-xs font-semibold text-foreground",
                                                        "Allowed Pubkeys ({allowed_pubkeys.read().len()})"
                                                    }
                                                    if allowed_pubkeys.read().is_empty() {
                                                        p { class: "text-xs text-muted-foreground", "None loaded (click Load)" }
                                                    } else {
                                                        for entry in allowed_pubkeys.read().iter() {
                                                            {
                                                                let pk_unallow = entry.pubkey.clone();
                                                                let ep_unallow = http_url.clone();
                                                                let c_unallow = caps.clone();
                                                                let can_unallow = caps.supports("unallowpubkey");
                                                                rsx! {
                                                                    div { key: "ap-{entry.pubkey}", class: "flex items-center justify-between gap-2 text-xs",
                                                                        div { class: "font-mono text-foreground truncate",
                                                                            "{format_npub_short(&entry.pubkey)}"
                                                                            if let Some(ref r) = entry.reason {
                                                                                span { class: "text-muted-foreground font-sans", " — {r}" }
                                                                            }
                                                                        }
                                                                        if can_unallow {
                                                                            button {
                                                                                r#type: "button",
                                                                                class: "px-2 py-0.5 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium text-foreground cursor-pointer shrink-0",
                                                                                onclick: move |_| {
                                                                                    let pk = pk_unallow.clone();
                                                                                    let ep = ep_unallow.clone();
                                                                                    let c = c_unallow.clone();
                                                                                    let t = toast;
                                                                                    spawn(async move {
                                                                                        if let Err(e) = call_nip86_rpc(&ep, &nip86::Nip86Request::unallow_pubkey(&pk, None)).await {
                                                                                            t.error(e, ToastOptions::new());
                                                                                        } else {
                                                                                            refresh_active_tab(ep, ManageSubTab::Pubkeys, c);
                                                                                        }
                                                                                    });
                                                                                },
                                                                                "Remove"
                                                                            }
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }

                                            if !admins.read().is_empty() {
                                                div { class: "rounded-xl border border-border/60 p-3 space-y-1.5",
                                                    p { class: "text-xs font-semibold text-foreground", "Admins ({admins.read().len()})" }
                                                    for adm in admins.read().iter() {
                                                        {
                                                            let adm_methods = adm.methods.join(", ");
                                                            rsx! {
                                                                div { key: "adm-{adm.pubkey}", class: "text-xs font-mono text-foreground",
                                                                    "{format_npub_short(&adm.pubkey)}"
                                                                    if !adm.methods.is_empty() {
                                                                        span { class: "text-muted-foreground font-sans", " ({adm_methods})" }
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

                            // ── Sub-tab 2: Events Moderation ──
                            if cur_sub == ManageSubTab::Events {
                                {
                                    let can_allow = caps.supports("allowevent");
                                    let can_ban = caps.supports("banevent");
                                    let http_ev_allow = http_url.clone();
                                    let http_ev_ban = http_url.clone();
                                    let caps_e1 = caps.clone();
                                    let caps_e2 = caps.clone();
                                    rsx! {
                                        div { class: "space-y-4",
                                            div { class: "rounded-xl bg-muted/40 border border-border/60 p-3.5 space-y-2.5",
                                                p { class: "text-xs font-semibold text-foreground", "Moderate Event by ID" }
                                                div { class: "grid gap-2 sm:grid-cols-2",
                                                    input {
                                                        r#type: "text",
                                                        value: "{event_id_input}",
                                                        placeholder: "Event hex ID or note1...",
                                                        class: "px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground placeholder:text-muted-foreground",
                                                        oninput: move |e| event_id_input.set(e.value()),
                                                    }
                                                    input {
                                                        r#type: "text",
                                                        value: "{event_reason}",
                                                        placeholder: "Optional moderation reason",
                                                        class: "px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground placeholder:text-muted-foreground",
                                                        oninput: move |e| event_reason.set(e.value()),
                                                    }
                                                }
                                                div { class: "flex gap-2",
                                                    if can_allow {
                                                        button {
                                                            r#type: "button",
                                                            disabled: is_rpc_busy,
                                                            class: "px-3 py-1.5 rounded-xl bg-emerald-600 hover:bg-emerald-700 text-white text-xs font-semibold cursor-pointer disabled:opacity-50",
                                                            onclick: move |_| {
                                                                let raw = event_id_input.peek().trim().to_string();
                                                                let reason = event_reason.peek().trim().to_string();
                                                                let ep = http_ev_allow.clone();
                                                                let c = caps_e1.clone();
                                                                let t = toast;
                                                                match EventId::parse(&raw) {
                                                                    Ok(id) => {
                                                                        rpc_busy.set(true);
                                                                        spawn(async move {
                                                                            let r = (!reason.is_empty()).then_some(reason.as_str());
                                                                            match call_nip86_rpc(&ep, &nip86::Nip86Request::allow_event(&id.to_hex(), r)).await {
                                                                                Ok(_) => {
                                                                                    event_id_input.set(String::new());
                                                                                    t.success("Event allowed".to_string(), ToastOptions::new().duration(Duration::from_secs(2)));
                                                                                    refresh_active_tab(ep, ManageSubTab::Events, c);
                                                                                }
                                                                                Err(e) => {
                                                                                    t.error(e, ToastOptions::new());
                                                                                    rpc_busy.set(false);
                                                                                }
                                                                            }
                                                                        });
                                                                    }
                                                                    Err(e) => t.error(format!("Invalid event ID: {e}"), ToastOptions::new()),
                                                                }
                                                            },
                                                            "Allow Event"
                                                        }
                                                    }
                                                    if can_ban {
                                                        button {
                                                            r#type: "button",
                                                            disabled: is_rpc_busy,
                                                            class: "px-3 py-1.5 rounded-xl bg-destructive text-white text-xs font-semibold cursor-pointer disabled:opacity-50",
                                                            onclick: move |_| {
                                                                let raw = event_id_input.peek().trim().to_string();
                                                                let reason = event_reason.peek().trim().to_string();
                                                                let ep = http_ev_ban.clone();
                                                                let c = caps_e2.clone();
                                                                let t = toast;
                                                                match EventId::parse(&raw) {
                                                                    Ok(id) => {
                                                                        rpc_busy.set(true);
                                                                        spawn(async move {
                                                                            let r = (!reason.is_empty()).then_some(reason.as_str());
                                                                            match call_nip86_rpc(&ep, &nip86::Nip86Request::ban_event(&id.to_hex(), r)).await {
                                                                                Ok(_) => {
                                                                                    event_id_input.set(String::new());
                                                                                    t.success("Event banned".to_string(), ToastOptions::new().duration(Duration::from_secs(2)));
                                                                                    refresh_active_tab(ep, ManageSubTab::Events, c);
                                                                                }
                                                                                Err(e) => {
                                                                                    t.error(e, ToastOptions::new());
                                                                                    rpc_busy.set(false);
                                                                                }
                                                                            }
                                                                        });
                                                                    }
                                                                    Err(e) => t.error(format!("Invalid event ID: {e}"), ToastOptions::new()),
                                                                }
                                                            },
                                                            "Ban Event"
                                                        }
                                                    }
                                                }
                                            }

                                            div { class: "rounded-xl border border-border/60 p-3 space-y-2",
                                                p { class: "text-xs font-semibold text-foreground",
                                                    "Moderation Queue ({mod_events.read().len()})"
                                                }
                                                if mod_events.read().is_empty() {
                                                    p { class: "text-xs text-muted-foreground", "Queue empty (or click Load)" }
                                                } else {
                                                    for item in mod_events.read().iter() {
                                                        {
                                                            let id_a = item.id.clone();
                                                            let id_b = item.id.clone();
                                                            let ep_a = http_url.clone();
                                                            let ep_b = http_url.clone();
                                                            let c_a = caps.clone();
                                                            let c_b = caps.clone();
                                                            rsx! {
                                                                div {
                                                                    key: "mq-{item.id}",
                                                                    class: "flex items-center justify-between gap-2 py-1.5 border-t border-border/40",
                                                                    div { class: "min-w-0",
                                                                        p { class: "text-xs font-mono text-foreground truncate", "{item.id}" }
                                                                        if let Some(ref r) = item.reason {
                                                                            p { class: "text-[11px] text-muted-foreground", "{r}" }
                                                                        }
                                                                    }
                                                                    div { class: "flex gap-1.5 shrink-0",
                                                                        if can_allow {
                                                                            button {
                                                                                r#type: "button",
                                                                                class: "px-2 py-1 rounded-lg bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 text-[11px] font-semibold cursor-pointer",
                                                                                onclick: move |_| {
                                                                                    let id = id_a.clone();
                                                                                    let ep = ep_a.clone();
                                                                                    let c = c_a.clone();
                                                                                    let t = toast;
                                                                                    spawn(async move {
                                                                                        if let Err(e) = call_nip86_rpc(&ep, &nip86::Nip86Request::allow_event(&id, None)).await {
                                                                                            t.error(e, ToastOptions::new());
                                                                                        } else {
                                                                                            refresh_active_tab(ep, ManageSubTab::Events, c);
                                                                                        }
                                                                                    });
                                                                                },
                                                                                "Allow"
                                                                            }
                                                                        }
                                                                        if can_ban {
                                                                            button {
                                                                                r#type: "button",
                                                                                class: "px-2 py-1 rounded-lg bg-destructive/15 text-destructive text-[11px] font-semibold cursor-pointer",
                                                                                onclick: move |_| {
                                                                                    let id = id_b.clone();
                                                                                    let ep = ep_b.clone();
                                                                                    let c = c_b.clone();
                                                                                    let t = toast;
                                                                                    spawn(async move {
                                                                                        if let Err(e) = call_nip86_rpc(&ep, &nip86::Nip86Request::ban_event(&id, None)).await {
                                                                                            t.error(e, ToastOptions::new());
                                                                                        } else {
                                                                                            refresh_active_tab(ep, ManageSubTab::Events, c);
                                                                                        }
                                                                                    });
                                                                                },
                                                                                "Ban"
                                                                            }
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }

                                            if !banned_events.read().is_empty() {
                                                div { class: "rounded-xl border border-border/60 p-3 space-y-1.5",
                                                    p { class: "text-xs font-semibold text-foreground",
                                                        "Banned Events ({banned_events.read().len()})"
                                                    }
                                                    for item in banned_events.read().iter() {
                                                        {
                                                            let id_u = item.id.clone();
                                                            let ep_u = http_url.clone();
                                                            let c_u = caps.clone();
                                                            let can_unban_ev = caps.supports("unbanevent");
                                                            rsx! {
                                                                div { key: "be-{item.id}", class: "flex items-center justify-between gap-2 text-xs",
                                                                    p { class: "font-mono text-muted-foreground truncate", "{item.id}" }
                                                                    if can_unban_ev {
                                                                        button {
                                                                            r#type: "button",
                                                                            class: "px-2 py-0.5 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium text-foreground cursor-pointer shrink-0",
                                                                            onclick: move |_| {
                                                                                let id = id_u.clone();
                                                                                let ep = ep_u.clone();
                                                                                let c = c_u.clone();
                                                                                let t = toast;
                                                                                spawn(async move {
                                                                                    if let Err(e) = call_nip86_rpc(&ep, &nip86::Nip86Request::unban_event(&id, None)).await {
                                                                                        t.error(e, ToastOptions::new());
                                                                                    } else {
                                                                                        refresh_active_tab(ep, ManageSubTab::Events, c);
                                                                                    }
                                                                                });
                                                                            },
                                                                            "Unban"
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }

                                            if !allowed_events.read().is_empty() {
                                                div { class: "rounded-xl border border-border/60 p-3 space-y-1.5",
                                                    p { class: "text-xs font-semibold text-foreground",
                                                        "Allowed Events ({allowed_events.read().len()})"
                                                    }
                                                    for item in allowed_events.read().iter() {
                                                        {
                                                            let id_u = item.id.clone();
                                                            let ep_u = http_url.clone();
                                                            let c_u = caps.clone();
                                                            let can_unallow_ev = caps.supports("unallowevent");
                                                            rsx! {
                                                                div { key: "ae-{item.id}", class: "flex items-center justify-between gap-2 text-xs",
                                                                    p { class: "font-mono text-muted-foreground truncate", "{item.id}" }
                                                                    if can_unallow_ev {
                                                                        button {
                                                                            r#type: "button",
                                                                            class: "px-2 py-0.5 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium text-foreground cursor-pointer shrink-0",
                                                                            onclick: move |_| {
                                                                                let id = id_u.clone();
                                                                                let ep = ep_u.clone();
                                                                                let c = c_u.clone();
                                                                                let t = toast;
                                                                                spawn(async move {
                                                                                    if let Err(e) = call_nip86_rpc(&ep, &nip86::Nip86Request::unallow_event(&id, None)).await {
                                                                                        t.error(e, ToastOptions::new());
                                                                                    } else {
                                                                                        refresh_active_tab(ep, ManageSubTab::Events, c);
                                                                                    }
                                                                                });
                                                                            },
                                                                            "Remove"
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

                            // ── Sub-tab 3: Kinds ──
                            if cur_sub == ManageSubTab::Kinds {
                                {
                                    let can_allow_k = caps.supports("allowkind");
                                    let can_disallow_k = caps.supports("disallowkind");
                                    let ep_k1 = http_url.clone();
                                    let ep_k2 = http_url.clone();
                                    let c_k1 = caps.clone();
                                    let c_k2 = caps.clone();
                                    rsx! {
                                        div { class: "space-y-3",
                                            div { class: "flex flex-wrap gap-2 items-center",
                                                input {
                                                    r#type: "number",
                                                    value: "{kind_input}",
                                                    placeholder: "Kind number (e.g. 1, 1059)",
                                                    class: "w-48 px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                                    oninput: move |e| kind_input.set(e.value()),
                                                }
                                                if can_allow_k {
                                                    button {
                                                        r#type: "button",
                                                        disabled: is_rpc_busy,
                                                        class: "px-3 py-2 rounded-xl bg-emerald-600 hover:bg-emerald-700 text-white text-xs font-semibold cursor-pointer disabled:opacity-50",
                                                        onclick: move |_| {
                                                            let raw = kind_input.peek().trim().to_string();
                                                            let ep = ep_k1.clone();
                                                            let c = c_k1.clone();
                                                            let t = toast;
                                                            match raw.parse::<u16>() {
                                                                Ok(k) => {
                                                                    rpc_busy.set(true);
                                                                    spawn(async move {
                                                                        match call_nip86_rpc(&ep, &nip86::Nip86Request::allow_kind(k)).await {
                                                                            Ok(_) => {
                                                                                kind_input.set(String::new());
                                                                                t.success(format!("Allowed kind {k}"), ToastOptions::new().duration(Duration::from_secs(2)));
                                                                                refresh_active_tab(ep, ManageSubTab::Kinds, c);
                                                                            }
                                                                            Err(e) => {
                                                                                t.error(e, ToastOptions::new());
                                                                                rpc_busy.set(false);
                                                                            }
                                                                        }
                                                                    });
                                                                }
                                                                Err(_) => t.error("Enter a valid kind number (0-65535)".to_string(), ToastOptions::new()),
                                                            }
                                                        },
                                                        "Allow Kind"
                                                    }
                                                }
                                                if can_disallow_k {
                                                    button {
                                                        r#type: "button",
                                                        disabled: is_rpc_busy,
                                                        class: "px-3 py-2 rounded-xl bg-destructive text-white text-xs font-semibold cursor-pointer disabled:opacity-50",
                                                        onclick: move |_| {
                                                            let raw = kind_input.peek().trim().to_string();
                                                            let ep = ep_k2.clone();
                                                            let c = c_k2.clone();
                                                            let t = toast;
                                                            match raw.parse::<u16>() {
                                                                Ok(k) => {
                                                                    rpc_busy.set(true);
                                                                    spawn(async move {
                                                                        match call_nip86_rpc(&ep, &nip86::Nip86Request::disallow_kind(k)).await {
                                                                            Ok(_) => {
                                                                                kind_input.set(String::new());
                                                                                t.success(format!("Disallowed kind {k}"), ToastOptions::new().duration(Duration::from_secs(2)));
                                                                                refresh_active_tab(ep, ManageSubTab::Kinds, c);
                                                                            }
                                                                            Err(e) => {
                                                                                t.error(e, ToastOptions::new());
                                                                                rpc_busy.set(false);
                                                                            }
                                                                        }
                                                                    });
                                                                }
                                                                Err(_) => t.error("Enter a valid kind number (0-65535)".to_string(), ToastOptions::new()),
                                                            }
                                                        },
                                                        "Disallow Kind"
                                                    }
                                                }
                                            }
                                            div { class: "flex flex-wrap gap-1.5",
                                                if allowed_kinds.read().is_empty() {
                                                    p { class: "text-xs text-muted-foreground", "No allowed-kind list loaded (click Load)" }
                                                } else {
                                                    for k in allowed_kinds.read().iter() {
                                                        span {
                                                            key: "ak-{k}",
                                                            class: "px-2 py-0.5 rounded-full bg-emerald-500/12 border border-emerald-500/25 font-mono text-xs text-emerald-700 dark:text-emerald-300",
                                                            "allow:{k}"
                                                        }
                                                    }
                                                }
                                            }
                                            if !disallowed_kinds.read().is_empty() {
                                                div { class: "flex flex-wrap gap-1.5 pt-1",
                                                    for k in disallowed_kinds.read().iter() {
                                                        span {
                                                            key: "dk-{k}",
                                                            class: "px-2 py-0.5 rounded-full bg-destructive/12 border border-destructive/25 font-mono text-xs text-destructive",
                                                            "disallow:{k}"
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            // ── Sub-tab 4: IPs ──
                            if cur_sub == ManageSubTab::Ips {
                                {
                                    let can_block_ip = caps.supports("blockip");
                                    let can_unblock_ip = caps.supports("unblockip");
                                    let ep_ip1 = http_url.clone();
                                    let c_ip1 = caps.clone();
                                    rsx! {
                                        div { class: "space-y-3",
                                            div { class: "flex flex-wrap gap-2",
                                                input {
                                                    r#type: "text",
                                                    value: "{ip_input}",
                                                    placeholder: "IP address (IPv4 or IPv6)",
                                                    class: "flex-1 min-w-44 px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                                    oninput: move |e| ip_input.set(e.value()),
                                                }
                                                input {
                                                    r#type: "text",
                                                    value: "{ip_reason}",
                                                    placeholder: "Optional reason",
                                                    class: "flex-1 min-w-44 px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                                    oninput: move |e| ip_reason.set(e.value()),
                                                }
                                                if can_block_ip {
                                                    button {
                                                        r#type: "button",
                                                        disabled: is_rpc_busy,
                                                        class: "px-3 py-2 rounded-xl bg-destructive text-white text-xs font-semibold cursor-pointer disabled:opacity-50",
                                                        onclick: move |_| {
                                                            let ip = ip_input.peek().trim().to_string();
                                                            let reason = ip_reason.peek().trim().to_string();
                                                            if ip.is_empty() {
                                                                return;
                                                            }
                                                            let ep = ep_ip1.clone();
                                                            let c = c_ip1.clone();
                                                            let t = toast;
                                                            rpc_busy.set(true);
                                                            spawn(async move {
                                                                let r = (!reason.is_empty()).then_some(reason.as_str());
                                                                match call_nip86_rpc(&ep, &nip86::Nip86Request::block_ip(&ip, r)).await {
                                                                    Ok(_) => {
                                                                        ip_input.set(String::new());
                                                                        ip_reason.set(String::new());
                                                                        t.success("IP blocked".to_string(), ToastOptions::new().duration(Duration::from_secs(2)));
                                                                        refresh_active_tab(ep, ManageSubTab::Ips, c);
                                                                    }
                                                                    Err(e) => {
                                                                        t.error(e, ToastOptions::new());
                                                                        rpc_busy.set(false);
                                                                    }
                                                                }
                                                            });
                                                        },
                                                        "Block IP"
                                                    }
                                                }
                                            }
                                            div { class: "divide-y divide-border/60 rounded-xl border border-border/60 overflow-hidden",
                                                if blocked_ips.read().is_empty() {
                                                    p { class: "p-3 text-xs text-muted-foreground", "No blocked IPs loaded (click Load)" }
                                                } else {
                                                    for entry in blocked_ips.read().iter() {
                                                        {
                                                            let ip_u = entry.ip.clone();
                                                            let ep_u = http_url.clone();
                                                            let c_u = caps.clone();
                                                            rsx! {
                                                                div {
                                                                    key: "ip-{entry.ip}",
                                                                    class: "px-3.5 py-2.5 flex items-center justify-between gap-2 text-xs",
                                                                    div {
                                                                        span { class: "font-mono text-foreground", "{entry.ip}" }
                                                                        if let Some(ref r) = entry.reason {
                                                                            span { class: "text-muted-foreground", " — {r}" }
                                                                        }
                                                                    }
                                                                    if can_unblock_ip {
                                                                        button {
                                                                            r#type: "button",
                                                                            class: "px-2 py-1 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer",
                                                                            onclick: move |_| {
                                                                                let ip = ip_u.clone();
                                                                                let ep = ep_u.clone();
                                                                                let c = c_u.clone();
                                                                                let t = toast;
                                                                                spawn(async move {
                                                                                    if let Err(e) = call_nip86_rpc(&ep, &nip86::Nip86Request::unblock_ip(&ip)).await {
                                                                                        t.error(e, ToastOptions::new());
                                                                                    } else {
                                                                                        refresh_active_tab(ep, ManageSubTab::Ips, c);
                                                                                    }
                                                                                });
                                                                            },
                                                                            "Unblock"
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

                            // ── Sub-tab 5: Roles & Claims ──
                            if cur_sub == ManageSubTab::RolesClaims {
                                {
                                    let can_create_role = caps.supports("createrole");
                                    let can_edit_role = caps.supports("editrole");
                                    let can_del_role = caps.supports("deleterole");
                                    let can_assign = caps.supports("assignrole");
                                    let can_unassign = caps.supports("unassignrole");
                                    let can_create_claim = caps.supports("createclaim");
                                    let can_delete_claim =
                                        caps.supports("deleteclaim") || caps.supports("revokeclaim");
                                    let use_official_delete_claim = caps.supports("deleteclaim");
                                    let ep_cr = http_url.clone();
                                    let ep_er = http_url.clone();
                                    let ep_as = http_url.clone();
                                    let ep_un = http_url.clone();
                                    let ep_cl = http_url.clone();
                                    let c_cr = caps.clone();
                                    let c_er = caps.clone();
                                    let c_cl = caps.clone();
                                    rsx! {
                                        div { class: "space-y-4",
                                            // Create / Edit Role (official 5-element NIP-86 array: [id, label, description, color, order])
                                            if can_create_role || can_edit_role {
                                                div { class: "rounded-xl bg-muted/40 border border-border/60 p-3.5 space-y-2.5",
                                                    p { class: "text-xs font-semibold text-foreground", "Create or Edit Role ([id, label, description, color, order])" }
                                                    div { class: "grid gap-2 sm:grid-cols-3",
                                                        input {
                                                            r#type: "text",
                                                            value: "{role_id_input}",
                                                            placeholder: "Role ID",
                                                            class: "px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                                            oninput: move |e| role_id_input.set(e.value()),
                                                        }
                                                        input {
                                                            r#type: "text",
                                                            value: "{role_label_input}",
                                                            placeholder: "Label (optional)",
                                                            class: "px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                                            oninput: move |e| role_label_input.set(e.value()),
                                                        }
                                                        input {
                                                            r#type: "text",
                                                            value: "{role_desc_input}",
                                                            placeholder: "Description (optional)",
                                                            class: "px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                                            oninput: move |e| role_desc_input.set(e.value()),
                                                        }
                                                    }
                                                    div { class: "grid gap-2 sm:grid-cols-2",
                                                        input {
                                                            r#type: "number",
                                                            value: "{role_color_input}",
                                                            placeholder: "Color hue 0-360 (optional)",
                                                            class: "px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                                            oninput: move |e| role_color_input.set(e.value()),
                                                        }
                                                        input {
                                                            r#type: "number",
                                                            value: "{role_order_input}",
                                                            placeholder: "Display order (optional)",
                                                            class: "px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                                            oninput: move |e| role_order_input.set(e.value()),
                                                        }
                                                    }
                                                    div { class: "flex gap-2",
                                                        if can_create_role {
                                                            button {
                                                                r#type: "button",
                                                                disabled: is_rpc_busy,
                                                                class: "inline-flex items-center gap-1 px-3 py-1.5 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-xs font-semibold cursor-pointer disabled:opacity-50",
                                                                onclick: move |_| {
                                                                    let id = role_id_input.peek().trim().to_string();
                                                                    if id.is_empty() {
                                                                        return;
                                                                    }
                                                                    let label = role_label_input.peek().trim().to_string();
                                                                    let desc = role_desc_input.peek().trim().to_string();
                                                                    let color = role_color_input.peek().trim().parse::<u16>().ok();
                                                                    let order = role_order_input.peek().trim().parse::<i64>().ok();
                                                                    let spec = nip86::RoleSpec::new(id)
                                                                        .with_label((!label.is_empty()).then_some(label))
                                                                        .with_description((!desc.is_empty()).then_some(desc))
                                                                        .with_color(color)
                                                                        .with_order(order);
                                                                    let ep = ep_cr.clone();
                                                                    let c = c_cr.clone();
                                                                    let t = toast;
                                                                    rpc_busy.set(true);
                                                                    spawn(async move {
                                                                        match call_nip86_rpc(&ep, &nip86::Nip86Request::create_role(&spec)).await {
                                                                            Ok(_) => {
                                                                                role_id_input.set(String::new());
                                                                                role_label_input.set(String::new());
                                                                                role_desc_input.set(String::new());
                                                                                role_color_input.set(String::new());
                                                                                role_order_input.set(String::new());
                                                                                t.success("Role created".to_string(), ToastOptions::new().duration(Duration::from_secs(2)));
                                                                                refresh_active_tab(ep, ManageSubTab::RolesClaims, c);
                                                                            }
                                                                            Err(e) => {
                                                                                t.error(e, ToastOptions::new());
                                                                                rpc_busy.set(false);
                                                                            }
                                                                        }
                                                                    });
                                                                },
                                                                PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                                                "Create Role"
                                                            }
                                                        }
                                                        if can_edit_role {
                                                            button {
                                                                r#type: "button",
                                                                disabled: is_rpc_busy,
                                                                class: "px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground cursor-pointer disabled:opacity-50",
                                                                onclick: move |_| {
                                                                    let id = role_id_input.peek().trim().to_string();
                                                                    if id.is_empty() {
                                                                        return;
                                                                    }
                                                                    let label = role_label_input.peek().trim().to_string();
                                                                    let desc = role_desc_input.peek().trim().to_string();
                                                                    let color = role_color_input.peek().trim().parse::<u16>().ok();
                                                                    let order = role_order_input.peek().trim().parse::<i64>().ok();
                                                                    let spec = nip86::RoleSpec::new(id)
                                                                        .with_label((!label.is_empty()).then_some(label))
                                                                        .with_description((!desc.is_empty()).then_some(desc))
                                                                        .with_color(color)
                                                                        .with_order(order);
                                                                    let ep = ep_er.clone();
                                                                    let c = c_er.clone();
                                                                    let t = toast;
                                                                    rpc_busy.set(true);
                                                                    spawn(async move {
                                                                        match call_nip86_rpc(&ep, &nip86::Nip86Request::edit_role(&spec)).await {
                                                                            Ok(_) => {
                                                                                t.success("Role updated".to_string(), ToastOptions::new().duration(Duration::from_secs(2)));
                                                                                refresh_active_tab(ep, ManageSubTab::RolesClaims, c);
                                                                            }
                                                                            Err(e) => {
                                                                                t.error(e, ToastOptions::new());
                                                                                rpc_busy.set(false);
                                                                            }
                                                                        }
                                                                    });
                                                                },
                                                                "Edit Role"
                                                            }
                                                        }
                                                    }
                                                }
                                            }

                                            // Assign / Unassign Role
                                            if can_assign || can_unassign {
                                                div { class: "rounded-xl bg-muted/40 border border-border/60 p-3.5 space-y-2",
                                                    p { class: "text-xs font-semibold text-foreground", "Assign / Unassign Member Role" }
                                                    div { class: "flex flex-wrap gap-2",
                                                        input {
                                                            r#type: "text",
                                                            value: "{assign_pk_input}",
                                                            placeholder: "Member npub or hex pubkey",
                                                            class: "flex-1 min-w-44 px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                                            oninput: move |e| assign_pk_input.set(e.value()),
                                                        }
                                                        input {
                                                            r#type: "text",
                                                            value: "{assign_role_input}",
                                                            placeholder: "Role ID",
                                                            class: "w-40 px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                                            oninput: move |e| assign_role_input.set(e.value()),
                                                        }
                                                        if can_assign {
                                                            button {
                                                                r#type: "button",
                                                                class: "px-3 py-2 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-xs font-semibold cursor-pointer",
                                                                onclick: move |_| {
                                                                    let raw_pk = assign_pk_input.peek().trim().to_string();
                                                                    let role = assign_role_input.peek().trim().to_string();
                                                                    let ep = ep_as.clone();
                                                                    let t = toast;
                                                                    if let (Ok(pk), false) = (PublicKey::parse(&raw_pk), role.is_empty()) {
                                                                        spawn(async move {
                                                                            match call_nip86_rpc(&ep, &nip86::Nip86Request::assign_role(&pk.to_hex(), &role)).await {
                                                                                Ok(_) => t.success("Role assigned".to_string(), ToastOptions::new().duration(Duration::from_secs(2))),
                                                                                Err(e) => t.error(e, ToastOptions::new()),
                                                                            }
                                                                        });
                                                                    } else {
                                                                        t.error("Enter a valid pubkey and role ID".to_string(), ToastOptions::new());
                                                                    }
                                                                },
                                                                "Assign"
                                                            }
                                                        }
                                                        if can_unassign {
                                                            button {
                                                                r#type: "button",
                                                                class: "px-3 py-2 rounded-xl border border-destructive/30 bg-destructive/10 text-destructive text-xs font-semibold cursor-pointer",
                                                                onclick: move |_| {
                                                                    let raw_pk = assign_pk_input.peek().trim().to_string();
                                                                    let role = assign_role_input.peek().trim().to_string();
                                                                    let ep = ep_un.clone();
                                                                    let t = toast;
                                                                    if let (Ok(pk), false) = (PublicKey::parse(&raw_pk), role.is_empty()) {
                                                                        spawn(async move {
                                                                            match call_nip86_rpc(&ep, &nip86::Nip86Request::unassign_role(&pk.to_hex(), &role)).await {
                                                                                Ok(_) => t.success("Role unassigned".to_string(), ToastOptions::new().duration(Duration::from_secs(2))),
                                                                                Err(e) => t.error(e, ToastOptions::new()),
                                                                            }
                                                                        });
                                                                    } else {
                                                                        t.error("Enter a valid pubkey and role ID".to_string(), ToastOptions::new());
                                                                    }
                                                                },
                                                                "Unassign"
                                                            }
                                                        }
                                                    }
                                                }
                                            }

                                            // Mint Invite Claim (official NIP-86 createclaim: [claim])
                                            if can_create_claim {
                                                div { class: "rounded-xl bg-muted/40 border border-border/60 p-3.5 space-y-2.5",
                                                    p { class: "text-xs font-semibold text-foreground", "Create Invite Claim Code (NIP-86 createclaim)" }
                                                    div { class: "flex flex-wrap gap-2",
                                                        input {
                                                            r#type: "text",
                                                            value: "{claim_code_input}",
                                                            placeholder: "Claim code (blank to auto-generate)",
                                                            class: "flex-1 min-w-52 px-3 py-2 rounded-xl border border-border bg-background text-xs font-mono text-foreground",
                                                            oninput: move |e| claim_code_input.set(e.value()),
                                                        }
                                                        button {
                                                            r#type: "button",
                                                            disabled: is_rpc_busy,
                                                            class: "px-3.5 py-2 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-xs font-semibold cursor-pointer disabled:opacity-50",
                                                            onclick: move |_| {
                                                                let entered = claim_code_input.peek().trim().to_string();
                                                                let code = if entered.is_empty() {
                                                                    nostr::key::Keys::generate().public_key().to_hex()[..24].to_string()
                                                                } else {
                                                                    entered
                                                                };
                                                                let ep = ep_cl.clone();
                                                                let c = c_cl.clone();
                                                                let t = toast;
                                                                rpc_busy.set(true);
                                                                spawn(async move {
                                                                    match call_nip86_rpc(&ep, &nip86::Nip86Request::create_claim(&code)).await {
                                                                        Ok(val) => {
                                                                            let resolved = nip86::parse_single_claim(&val)
                                                                                .map(|entry| entry.code)
                                                                                .unwrap_or(code);
                                                                            created_claim_code.set(Some(resolved));
                                                                            claim_code_input.set(String::new());
                                                                            t.success("Invite claim code created".to_string(), ToastOptions::new().duration(Duration::from_secs(3)));
                                                                            refresh_active_tab(ep, ManageSubTab::RolesClaims, c);
                                                                        }
                                                                        Err(e) => {
                                                                            t.error(e, ToastOptions::new());
                                                                            rpc_busy.set(false);
                                                                        }
                                                                    }
                                                                });
                                                            },
                                                            "Create Claim"
                                                        }
                                                    }
                                                    if let Some(ref code) = *created_claim_code.read() {
                                                        div { class: "rounded-lg bg-emerald-500/10 border border-emerald-500/25 px-3 py-2 text-xs font-mono text-emerald-700 dark:text-emerald-300 break-all",
                                                            "New claim code: {code}"
                                                        }
                                                    }
                                                }
                                            }

                                            // Existing Roles & Claims lists
                                            div { class: "grid gap-3 sm:grid-cols-2",
                                                div { class: "rounded-xl border border-border/60 p-3 space-y-2",
                                                    p { class: "text-xs font-semibold text-foreground", "Roles ({roles.read().len()})" }
                                                    if roles.read().is_empty() {
                                                        p { class: "text-xs text-muted-foreground", "None loaded" }
                                                    } else {
                                                        for r in roles.read().iter() {
                                                            {
                                                                let r_del = r.name.clone();
                                                                let ep_del = http_url.clone();
                                                                let c_del = caps.clone();
                                                                rsx! {
                                                                    div { key: "n86r-{r.name}", class: "flex items-center justify-between gap-2 text-xs",
                                                                        span { class: "font-medium text-foreground", "{r.name}" }
                                                                        if can_del_role {
                                                                            button {
                                                                                r#type: "button",
                                                                                aria_label: "Delete role",
                                                                                class: "p-1 rounded-lg text-muted-foreground hover:text-destructive cursor-pointer",
                                                                                onclick: move |_| {
                                                                                    let name = r_del.clone();
                                                                                    let ep = ep_del.clone();
                                                                                    let c = c_del.clone();
                                                                                    let t = toast;
                                                                                    spawn(async move {
                                                                                        if let Err(e) = call_nip86_rpc(&ep, &nip86::Nip86Request::delete_role(&name)).await {
                                                                                            t.error(e, ToastOptions::new());
                                                                                        } else {
                                                                                            refresh_active_tab(ep, ManageSubTab::RolesClaims, c);
                                                                                        }
                                                                                    });
                                                                                },
                                                                                TrashIcon { class: "w-3.5 h-3.5".to_string() }
                                                                            }
                                                                        }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                                div { class: "rounded-xl border border-border/60 p-3 space-y-2",
                                                    p { class: "text-xs font-semibold text-foreground", "Claims ({claims.read().len()})" }
                                                    if claims.read().is_empty() {
                                                        p { class: "text-xs text-muted-foreground", "None loaded" }
                                                    } else {
                                                        for cl in claims.read().iter() {
                                                            {
                                                                let code_rev = cl.code.clone();
                                                                let ep_rev = http_url.clone();
                                                                let c_rev = caps.clone();
                                                                rsx! {
                                                                    div { key: "cl-{cl.code}", class: "flex items-center justify-between gap-2 text-xs",
                                                                        span { class: "font-mono text-foreground truncate", "{cl.code}" }
                                                                        if can_delete_claim {
                                                                            button {
                                                                                r#type: "button",
                                                                                class: "px-2 py-0.5 rounded-lg bg-destructive/10 text-destructive text-[11px] font-medium cursor-pointer",
                                                                                onclick: move |_| {
                                                                                    let code = code_rev.clone();
                                                                                    let ep = ep_rev.clone();
                                                                                    let c = c_rev.clone();
                                                                                    let t = toast;
                                                                                    spawn(async move {
                                                                                        let req = if use_official_delete_claim {
                                                                                            nip86::Nip86Request::delete_claim(&code)
                                                                                        } else {
                                                                                            nip86::Nip86Request::revoke_claim(&code)
                                                                                        };
                                                                                        if let Err(e) = call_nip86_rpc(&ep, &req).await {
                                                                                            t.error(e, ToastOptions::new());
                                                                                        } else {
                                                                                            refresh_active_tab(ep, ManageSubTab::RolesClaims, c);
                                                                                        }
                                                                                    });
                                                                                },
                                                                                "Delete"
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

                            // ── Sub-tab 6: Relay Metadata & Stats ──
                            if cur_sub == ManageSubTab::Metadata {
                                {
                                    let ep_m1 = http_url.clone();
                                    let ep_m2 = http_url.clone();
                                    let ep_m3 = http_url.clone();
                                    let ep_m4 = http_url.clone();
                                    rsx! {
                                        div { class: "space-y-3",
                                            if caps.supports("changerelayname") {
                                                div { class: "flex gap-2",
                                                    input {
                                                        r#type: "text",
                                                        value: "{meta_name}",
                                                        placeholder: "New relay name",
                                                        class: "flex-1 px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                                        oninput: move |e| meta_name.set(e.value()),
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "px-3 py-2 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-xs font-semibold cursor-pointer",
                                                        onclick: move |_| {
                                                            let v = meta_name.peek().clone();
                                                            let ep = ep_m1.clone();
                                                            let t = toast;
                                                            spawn(async move {
                                                                match call_nip86_rpc(&ep, &nip86::Nip86Request::change_relay_name(&v)).await {
                                                                    Ok(_) => t.success("Relay name updated".to_string(), ToastOptions::new().duration(Duration::from_secs(2))),
                                                                    Err(e) => t.error(e, ToastOptions::new()),
                                                                }
                                                            });
                                                        },
                                                        "Update Name"
                                                    }
                                                }
                                            }
                                            if caps.supports("changerelaydescription") {
                                                div { class: "flex gap-2",
                                                    input {
                                                        r#type: "text",
                                                        value: "{meta_desc}",
                                                        placeholder: "New relay description",
                                                        class: "flex-1 px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                                        oninput: move |e| meta_desc.set(e.value()),
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "px-3 py-2 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-xs font-semibold cursor-pointer",
                                                        onclick: move |_| {
                                                            let v = meta_desc.peek().clone();
                                                            let ep = ep_m2.clone();
                                                            let t = toast;
                                                            spawn(async move {
                                                                match call_nip86_rpc(&ep, &nip86::Nip86Request::change_relay_description(&v)).await {
                                                                    Ok(_) => t.success("Relay description updated".to_string(), ToastOptions::new().duration(Duration::from_secs(2))),
                                                                    Err(e) => t.error(e, ToastOptions::new()),
                                                                }
                                                            });
                                                        },
                                                        "Update Description"
                                                    }
                                                }
                                            }
                                            if caps.supports("changerelayicon") {
                                                div { class: "flex gap-2",
                                                    input {
                                                        r#type: "url",
                                                        value: "{meta_icon}",
                                                        placeholder: "https://... relay icon URL",
                                                        class: "flex-1 px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                                        oninput: move |e| meta_icon.set(e.value()),
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "px-3 py-2 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-xs font-semibold cursor-pointer",
                                                        onclick: move |_| {
                                                            let v = meta_icon.peek().clone();
                                                            let ep = ep_m3.clone();
                                                            let t = toast;
                                                            spawn(async move {
                                                                match call_nip86_rpc(&ep, &nip86::Nip86Request::change_relay_icon(&v)).await {
                                                                    Ok(_) => t.success("Relay icon updated".to_string(), ToastOptions::new().duration(Duration::from_secs(2))),
                                                                    Err(e) => t.error(e, ToastOptions::new()),
                                                                }
                                                            });
                                                        },
                                                        "Update Icon"
                                                    }
                                                }
                                            }
                                            if caps.supports("changerelaybanner") {
                                                div { class: "flex gap-2",
                                                    input {
                                                        r#type: "url",
                                                        value: "{meta_banner}",
                                                        placeholder: "https://... relay banner URL",
                                                        class: "flex-1 px-3 py-2 rounded-xl border border-border bg-background text-xs text-foreground",
                                                        oninput: move |e| meta_banner.set(e.value()),
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "px-3 py-2 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-xs font-semibold cursor-pointer",
                                                        onclick: move |_| {
                                                            let v = meta_banner.peek().clone();
                                                            let ep = ep_m4.clone();
                                                            let t = toast;
                                                            spawn(async move {
                                                                match call_nip86_rpc(&ep, &nip86::Nip86Request::change_relay_banner(&v)).await {
                                                                    Ok(_) => t.success("Relay banner updated".to_string(), ToastOptions::new().duration(Duration::from_secs(2))),
                                                                    Err(e) => t.error(e, ToastOptions::new()),
                                                                }
                                                            });
                                                        },
                                                        "Update Banner"
                                                    }
                                                }
                                            }
                                            if let Some(ref st) = *relay_stats.read() {
                                                if !st.fields.is_empty() {
                                                    div { class: "rounded-xl border border-border/60 p-3 space-y-1.5",
                                                        p { class: "text-xs font-semibold text-foreground", "Relay Stats" }
                                                        for (k, v) in st.fields.iter() {
                                                            div { key: "st-{k}", class: "flex justify-between gap-2 text-xs font-mono",
                                                                span { class: "text-muted-foreground", "{k}" }
                                                                span { class: "text-foreground", "{v}" }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                            if !extensions.is_empty() {
                                                div { class: "rounded-xl bg-muted/40 border border-border/60 p-3 text-xs text-muted-foreground",
                                                    "Optional relay extensions advertised: {extensions_summary}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            } else {
                div { class: "rounded-xl bg-muted/40 border border-border/60 p-4 text-xs text-muted-foreground space-y-1.5",
                    div { class: "flex items-center gap-2 text-foreground font-medium",
                        LockIcon { class: "w-4 h-4 text-amber-500".to_string() }
                        span { "Verify admin privileges via NIP-86 supportedmethods" }
                    }
                    p {
                        "Click Admin Check to sign a NIP-98 POST request (application/nostr+json+rpc) and discover which management methods this relay grants your account."
                    }
                }
            }
        }
    }
}

#[component]
pub fn RelayDetail(relay_id: String) -> Element {
    let toast = consume_toast();
    let auth = auth_store::AUTH_STATE.read();
    let mut relay_id_sig = use_signal(|| relay_id.clone());
    let mut active_tab = use_signal(|| RelayDetailTab::Overview);
    let mut monitor_reports = use_signal(Vec::<nip66::RelayDiscoveryData>::new);
    let mut reconnecting = use_signal(|| false);
    let mut reload_tick = use_signal(|| 0u32);

    use_effect(use_reactive(&relay_id, move |next| {
        if *relay_id_sig.peek() != next {
            relay_id_sig.set(next);
            active_tab.set(RelayDetailTab::Overview);
            monitor_reports.set(Vec::new());
        }
    }));

    let detail = use_resource(move || {
        let relay_id = relay_id_sig.read().clone();
        let _tick = *reload_tick.read();
        async move {
            let relay_url = decode_relay_route_id(&relay_id)?;
            let http_url = relay_http_url(&relay_url)?;
            let normalized_relay_url = normalize_known_relay_url(&relay_url);
            let display_info = nostr_client::get_relay_display_info().await;
            let stats = display_info
                .iter()
                .find(|info| normalize_known_relay_url(&info.url) == normalized_relay_url)
                .cloned();
            let known_relays = build_known_relay_set(Some(&display_info));
            let (info, metadata_error) = if !known_relays.contains(&normalized_relay_url) {
                return Err(format!("Unknown relay: {relay_url}"));
            } else if relay::is_relay_blocked(&relay_url) {
                (
                    None,
                    Some("Relay metadata fetch skipped because this relay is blocked".to_string()),
                )
            } else {
                match fetch_nip11_document(&http_url).await {
                    Ok(info) => (Some(info), None),
                    Err(error) => (None, Some(error)),
                }
            };

            Ok::<RelayDetailData, String>(RelayDetailData {
                relay_url,
                http_url,
                info,
                stats,
                metadata_error,
            })
        }
    });

    let pinned_since = use_pinned_since(relay_id_sig.read().clone());
    let monitor_filter = use_memo(move || {
        detail
            .read()
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .filter(|d| !d.relay_url.is_empty())
            .map(|d| {
                // Keep historical monitor reports up to 7 days back, anchored deterministically
                // on the component's pinned timestamp so re-renders never churn the subscription.
                let lookback = pinned_since.as_secs().saturating_sub(7 * 86_400);
                nip66::discovery_filter_for_relay(&d.relay_url)
                    .since(nostr::types::Timestamp::from(lookback))
            })
    });

    {
        let mut reports = monitor_reports;
        use_relay_subscription(monitor_filter(), move |event: &nostr::event::Event| {
            if let Some(parsed) = nip66::parse_relay_discovery(event) {
                let mut current = reports.write();
                if !current
                    .iter()
                    .any(|d| d.monitor_pubkey == parsed.monitor_pubkey && d.created_at == parsed.created_at)
                {
                    current.push(parsed);
                    current.sort_compact_by_key(|b| std::cmp::Reverse(b.created_at));
                    current.truncate(5);
                }
            }
        });
    }

    let header_title = detail
        .read()
        .as_ref()
        .and_then(|res| res.as_ref().ok())
        .and_then(|d| {
            d.info
                .as_ref()
                .and_then(|i| i.name.clone())
                .filter(|n| !n.trim().is_empty())
                .or_else(|| Some(d.relay_url.clone()))
        })
        .unwrap_or_else(|| "Relay Details".to_string());

    let header_relay_url = detail
        .read()
        .as_ref()
        .and_then(|res| res.as_ref().ok())
        .map(|d| d.relay_url.clone());
    let has_pool_entry = detail
        .read()
        .as_ref()
        .and_then(|res| res.as_ref().ok())
        .is_some_and(|d| d.stats.is_some());

    let cur_tab = *active_tab.read();

    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player",
            SettingsPageHeader {
                title: header_title,
                subtitle: header_relay_url.clone(),
                back_to: Some(Route::SettingsRelays {}),
                icon: Some(rsx! {
                    div { class: "w-7 h-7 rounded-full bg-blue-500/12 text-blue-500 flex items-center justify-center",
                        GlobeIcon { class: "w-4 h-4".to_string() }
                    }
                }),
                right: header_relay_url.clone().map(|url_for_reconnect| {
                    let is_busy = *reconnecting.read();
                    let toast_rec = toast;
                    rsx! {
                        if has_pool_entry {
                            button {
                                r#type: "button",
                                disabled: is_busy,
                                class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full border border-border bg-card hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer disabled:opacity-50",
                                onclick: move |_| {
                                    let target = url_for_reconnect.clone();
                                    let t = toast_rec;
                                    reconnecting.set(true);
                                    spawn(async move {
                                        if let Some(client) = nostr_client::get_client() {
                                            match RelayUrl::parse(&target) {
                                                Ok(parsed) => {
                                                    match relay::connection::force_reconnect_relay(&client, &parsed).await {
                                                        Ok(()) => {
                                                            t.success(
                                                                "Relay reconnect requested".to_string(),
                                                                ToastOptions::new().duration(Duration::from_secs(2)),
                                                            );
                                                            let next = reload_tick.peek().wrapping_add(1);
                                                            reload_tick.set(next);
                                                        }
                                                        Err(e) => {
                                                            t.error(e, ToastOptions::new());
                                                        }
                                                    }
                                                }
                                                Err(e) => {
                                                    t.error(format!("Invalid relay URL: {e}"), ToastOptions::new());
                                                }
                                            }
                                        }
                                        reconnecting.set(false);
                                    });
                                },
                                RefreshIcon {
                                    class: if is_busy {
                                        "w-3.5 h-3.5 animate-spin".to_string()
                                    } else {
                                        "w-3.5 h-3.5".to_string()
                                    },
                                }
                                span { class: "hidden sm:inline", "Reconnect" }
                            }
                        }
                    }
                }),
            }

            div { class: "max-w-4xl mx-auto px-4 py-6 space-y-5",
                match &*detail.read() {
                    Some(Ok(data)) => {
                        let info = data.info.clone();
                        let stats = data.stats.clone();
                        let metadata_error = data.metadata_error.clone();
                        let relay_url = data.relay_url.clone();
                        let http_url = data.http_url.clone();
                        let limitation = info.as_ref().and_then(|info| info.limitation.clone());
                        let fees = info.as_ref().and_then(|info| info.fees.clone());
                        let pubkey = info.as_ref().and_then(|info| info.pubkey);
                        let self_pubkey = info.as_ref().and_then(|info| info.self_pubkey);
                        let supports_nip43 = info
                            .as_ref()
                            .and_then(|i| i.supported_nips.as_ref())
                            .is_some_and(|nips| nips.contains(&43));
                        let user_hex = auth.pubkey.as_deref();
                        let is_nip11_owner = auth.is_authenticated
                            && user_hex.is_some_and(|u| {
                                pubkey.is_some_and(|pk| pk.to_hex() == u)
                                    || self_pubkey.is_some_and(|pk| pk.to_hex() == u)
                            });
                        let limitation_rows = limitation
                            .as_ref()
                            .map(limitation_rows)
                            .unwrap_or_default();
                        let (admission, subscription, publication) = fees
                            .as_ref()
                            .map(|fees| {
                                (
                                    fee_section_rows(&fees.admission),
                                    fee_section_rows(&fees.subscription),
                                    fee_section_rows(&fees.publication),
                                )
                            })
                            .unwrap_or_default();
                        let retention = info
                            .as_ref()
                            .map(retention_rows)
                            .unwrap_or_default();
                        let relay_name = info
                            .as_ref()
                            .and_then(|info| info.name.clone())
                            .filter(|n| !n.trim().is_empty())
                            .unwrap_or_else(|| relay_url.clone());

                        let mut tabs = vec![
                            (RelayDetailTab::Overview, "Overview"),
                            (RelayDetailTab::Checkup, "Health Checkup"),
                        ];
                        if supports_nip43 {
                            tabs.push((RelayDetailTab::Members, "Members & Roles (NIP-43)"));
                        }
                        if auth.is_authenticated {
                            tabs.push((RelayDetailTab::Manage, "Manage (NIP-86)"));
                        }

                        rsx! {
                            div { class: "space-y-5",
                                // Tab navigation bar
                                div { class: "overflow-x-auto scrollbar-hide -mx-1 px-1",
                                    div { class: "inline-flex items-center gap-1.5 min-w-max border-b border-border/70 pb-2",
                                        for (tab, label) in tabs {
                                            {
                                                let active = cur_tab == tab;
                                                let btn_cls = if active {
                                                    "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl bg-blue-500/12 text-blue-600 dark:text-blue-400 border border-blue-500/25 text-xs font-semibold transition cursor-pointer"
                                                } else {
                                                    "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl bg-muted/50 text-muted-foreground hover:text-foreground hover:bg-accent border border-transparent text-xs font-medium transition cursor-pointer"
                                                };
                                                rsx! {
                                                    button {
                                                        key: "{label}",
                                                        r#type: "button",
                                                        class: "{btn_cls}",
                                                        onclick: move |_| active_tab.set(tab),
                                                        span { "{label}" }
                                                        if tab == RelayDetailTab::Manage && is_nip11_owner {
                                                            span { class: "px-1.5 py-0.2 rounded-full bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 text-[10px]",
                                                                "Admin"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }

                                if cur_tab == RelayDetailTab::Checkup {
                                    RelayCheckupPanel { relay_url: relay_url.clone() }
                                } else if cur_tab == RelayDetailTab::Members && supports_nip43 {
                                    Nip43MembersPanel {
                                        relay_url: relay_url.clone(),
                                        relay_self_pubkey: self_pubkey,
                                    }
                                } else if cur_tab == RelayDetailTab::Manage && auth.is_authenticated {
                                    Nip86ManagePanel {
                                        relay_url: relay_url.clone(),
                                        http_url: http_url.clone(),
                                        is_nip11_owner,
                                    }
                                } else {
                                    SettingsSectionCard {
                                        title: relay_name,
                                        description: info.as_ref().and_then(|i| i.description.clone()),
                                        protocol_tag: Some("NIP-11".to_string()),
                                        tone: SettingsTone::Primary,
                                        icon: Some(if let Some(icon) = info
                                            .as_ref()
                                            .and_then(|info| info.icon.clone())
                                            .filter(|icon| is_valid_http_url(icon.as_str()))
                                        {
                                            rsx! {
                                                img {
                                                    class: "w-10 h-10 rounded-xl object-cover bg-muted",
                                                    src: "{icon}",
                                                    alt: "Relay icon",
                                                }
                                            }
                                        } else {
                                            rsx! {
                                                GlobeIcon { class: "w-5 h-5".to_string() }
                                            }
                                        }),
                                        header_action: stats.as_ref().map(|s| {
                                            let tone = match s.status_str() {
                                                "Connected" => SettingsTone::Emerald,
                                                "Connecting" | "Pending" => SettingsTone::Amber,
                                                _ => SettingsTone::Neutral,
                                            };
                                            rsx! {
                                                SettingsStatusPill {
                                                    label: s.status_str().to_string(),
                                                    tone,
                                                }
                                            }
                                        }),

                                        if let Some(error) = metadata_error {
                                            div { class: "rounded-xl border border-amber-500/30 bg-amber-500/10 p-3.5 text-xs text-amber-700 dark:text-amber-300 flex items-start gap-2",
                                                AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                                                span { "NIP-11 metadata unavailable: {error}" }
                                            }
                                        }

                                        div { class: "space-y-2 text-sm",
                                            div { class: "flex flex-col sm:flex-row sm:items-center gap-1 sm:gap-2",
                                                span { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground sm:w-24 shrink-0",
                                                    "WebSocket"
                                                }
                                                span { class: "font-mono text-xs text-foreground break-all", "{relay_url}" }
                                            }
                                            div { class: "flex flex-col sm:flex-row sm:items-center gap-1 sm:gap-2",
                                                span { class: "text-xs font-semibold uppercase tracking-wider text-muted-foreground sm:w-24 shrink-0",
                                                    "NIP-11"
                                                }
                                                a {
                                                    href: "{http_url}",
                                                    target: "_blank",
                                                    rel: "noopener noreferrer",
                                                    class: "inline-flex items-center gap-1 font-mono text-xs text-blue-600 dark:text-blue-400 hover:underline break-all",
                                                    span { "{http_url}" }
                                                    ExternalLinkIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                                }
                                            }
                                        }

                                        if info.is_some() {
                                            div { class: "grid gap-3 sm:grid-cols-2 pt-2 border-t border-border/60",
                                                if let Some(software) = info.as_ref().and_then(|info| info.software.clone()) {
                                                    div { class: "rounded-xl bg-muted/40 border border-border/60 p-3",
                                                        p { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground mb-1", "Software" }
                                                        if is_valid_http_url(&software) {
                                                            a {
                                                                href: "{software}",
                                                                target: "_blank",
                                                                rel: "noopener noreferrer",
                                                                class: "text-xs text-blue-600 dark:text-blue-400 hover:underline break-all",
                                                                "{software}"
                                                            }
                                                        } else {
                                                            p { class: "text-xs text-foreground break-all", "{software}" }
                                                        }
                                                    }
                                                }
                                                if let Some(version) = info.as_ref().and_then(|info| info.version.clone()) {
                                                    div { class: "rounded-xl bg-muted/40 border border-border/60 p-3",
                                                        p { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground mb-1", "Version" }
                                                        p { class: "text-xs font-mono text-foreground", "{version}" }
                                                    }
                                                }
                                                if let Some(contact) = info.as_ref().and_then(|info| info.contact.clone()) {
                                                    div { class: "rounded-xl bg-muted/40 border border-border/60 p-3",
                                                        p { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground mb-1", "Contact" }
                                                        p { class: "text-xs text-foreground break-all", "{contact}" }
                                                    }
                                                }
                                                if let Some(pubkey) = pubkey {
                                                    {
                                                        let pk_hex = pubkey.to_hex();
                                                        let pk_label = format_npub_short(&pk_hex);
                                                        rsx! {
                                                            div { class: "rounded-xl bg-muted/40 border border-border/60 p-3",
                                                                p { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground mb-1", "Admin" }
                                                                Link {
                                                                    to: Route::AddressViewer { address: crate::utils::nips::nip19_urls::profile_route_id(&pk_hex) },
                                                                    class: "text-xs font-mono text-blue-600 dark:text-blue-400 hover:underline break-all",
                                                                    "{pk_label}"
                                                                }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }

                                        if let Some(nips) = info.as_ref().and_then(|info| info.supported_nips.clone()) {
                                            if !nips.is_empty() {
                                                div { class: "pt-2 border-t border-border/60",
                                                    p { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground mb-2", "Supported NIPs" }
                                                    div { class: "flex flex-wrap gap-1.5",
                                                        for nip in nips {
                                                            span { key: "nip-{nip}", class: "px-2 py-0.5 rounded-full bg-muted text-muted-foreground border border-border/60 text-xs font-medium",
                                                                "NIP-{nip}"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }

                                        if let Some(payments_url) = info.as_ref().and_then(|info| info.payments_url.clone()) {
                                            div { class: "pt-2 border-t border-border/60",
                                                p { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground mb-1", "Payments URL" }
                                                if is_valid_http_url(payments_url.as_str()) {
                                                    a {
                                                        href: "{payments_url}",
                                                        target: "_blank",
                                                        rel: "noopener noreferrer",
                                                        class: "inline-flex items-center gap-1 text-xs text-blue-600 dark:text-blue-400 hover:underline break-all",
                                                        span { "{payments_url}" }
                                                        ExternalLinkIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                                    }
                                                } else {
                                                    p { class: "text-xs text-foreground break-all", "{payments_url}" }
                                                }
                                            }
                                        }
                                    }

                                    if let Some(stats) = stats {
                                        SettingsSectionCard {
                                            title: "Live Connection Stats".to_string(),
                                            tone: SettingsTone::Emerald,
                                            icon: Some(rsx! {
                                                ShieldIcon { class: "w-5 h-5".to_string() }
                                            }),
                                            div { class: "grid gap-3 sm:grid-cols-2 text-sm",
                                                div { class: "rounded-xl bg-muted/40 border border-border/60 p-3.5",
                                                    p { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground", "Status" }
                                                    p { class: "text-sm font-semibold text-foreground mt-1", "{stats.status_str()}" }
                                                }
                                                div { class: "rounded-xl bg-muted/40 border border-border/60 p-3.5",
                                                    p { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground", "Traffic" }
                                                    p { class: "text-sm font-mono text-foreground mt-1",
                                                        "In {format_bytes(stats.bytes_received)} · Out {format_bytes(stats.bytes_sent)}"
                                                    }
                                                }
                                                div { class: "rounded-xl bg-muted/40 border border-border/60 p-3.5",
                                                    p { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground", "Flags" }
                                                    p { class: "text-sm font-mono text-foreground mt-1",
                                                        if stats.has_read || stats.has_write || stats.is_gossip {
                                                            if stats.has_read { "Read " }
                                                            if stats.has_write { "Write " }
                                                            if stats.is_gossip { "Gossip" }
                                                        } else {
                                                            "—"
                                                        }
                                                    }
                                                }
                                                div { class: "rounded-xl bg-muted/40 border border-border/60 p-3.5",
                                                    p { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground", "Reliability" }
                                                    p { class: "text-sm text-foreground mt-1 tabular-nums",
                                                        "{stats.successful_connections}/{stats.connection_attempts} attempts · {stats.success_rate.round().clamp(0.0, 100.0) as u8}%"
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    if !limitation_rows.is_empty() || !admission.is_empty() || !subscription.is_empty() || !publication.is_empty() || !retention.is_empty() {
                                        SettingsSectionCard {
                                            title: "Limits & Policies".to_string(),
                                            tone: SettingsTone::Neutral,
                                            icon: Some(rsx! {
                                                InfoIcon { class: "w-5 h-5".to_string() }
                                            }),
                                            if !limitation_rows.is_empty() {
                                                div { class: "rounded-xl border border-border/70 overflow-hidden divide-y divide-border/60",
                                                    for (index, (label, value)) in limitation_rows.into_iter().enumerate() {
                                                        div {
                                                            key: "limitation-{index}",
                                                            class: "grid grid-cols-[minmax(0,1fr)_minmax(0,1fr)] gap-3 px-4 py-2.5 text-xs sm:text-sm",
                                                            span { class: "font-medium text-foreground", "{label}" }
                                                            span { class: "font-mono text-muted-foreground break-all text-right", "{value}" }
                                                        }
                                                    }
                                                }
                                            }

                                            if !admission.is_empty() || !subscription.is_empty() || !publication.is_empty() {
                                                div { class: "grid gap-3 sm:grid-cols-3",
                                                    if !admission.is_empty() {
                                                        div { class: "rounded-xl bg-muted/40 border border-border/60 p-3.5 space-y-1",
                                                            p { class: "text-xs font-semibold text-foreground", "Admission" }
                                                            for (index, row) in admission.into_iter().enumerate() {
                                                                p { key: "admission-{index}", class: "text-xs text-muted-foreground", "{row}" }
                                                            }
                                                        }
                                                    }
                                                    if !subscription.is_empty() {
                                                        div { class: "rounded-xl bg-muted/40 border border-border/60 p-3.5 space-y-1",
                                                            p { class: "text-xs font-semibold text-foreground", "Subscription" }
                                                            for (index, row) in subscription.into_iter().enumerate() {
                                                                p { key: "subscription-{index}", class: "text-xs text-muted-foreground", "{row}" }
                                                            }
                                                        }
                                                    }
                                                    if !publication.is_empty() {
                                                        div { class: "rounded-xl bg-muted/40 border border-border/60 p-3.5 space-y-1",
                                                            p { class: "text-xs font-semibold text-foreground", "Publication" }
                                                            for (index, row) in publication.into_iter().enumerate() {
                                                                p { key: "publication-{index}", class: "text-xs text-muted-foreground", "{row}" }
                                                            }
                                                        }
                                                    }
                                                }
                                            }

                                            if !retention.is_empty() {
                                                div { class: "space-y-2",
                                                    for (index, row) in retention.into_iter().enumerate() {
                                                        div { key: "retention-{index}", class: "rounded-xl bg-muted/40 border border-border/60 p-3 text-xs text-muted-foreground", "{row}" }
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    {
                                        let reports = monitor_reports.read();
                                        if !reports.is_empty() {
                                            rsx! {
                                                SettingsSectionCard {
                                                    title: "Relay Monitor Reports".to_string(),
                                                    protocol_tag: Some("NIP-66".to_string()),
                                                    tone: SettingsTone::Cyan,
                                                    div { class: "space-y-3",
                                                        for report in reports.iter() {
                                                            {
                                                                let monitor_hex = report.monitor_pubkey.to_hex();
                                                                let monitor_label = format_npub_short(&monitor_hex);
                                                                let created_ago = {
                                                                    let now = crate::platform::timestamp::now_secs();
                                                                    let diff = now.saturating_sub(report.created_at.as_secs());
                                                                    if diff < 3600 {
                                                                        format!("{}m ago", diff / 60)
                                                                    } else if diff < 86400 {
                                                                        format!("{}h ago", diff / 3600)
                                                                    } else {
                                                                        format!("{}d ago", diff / 86400)
                                                                    }
                                                                };
                                                                let is_neg = report.requirements.iter().map(|r| (r.0.clone(), r.1)).collect::<Vec<_>>();
                                                                rsx! {
                                                                    div { key: "{monitor_hex}", class: "p-3.5 bg-muted/40 border border-border/60 rounded-xl space-y-2",
                                                                        div { class: "flex items-center justify-between gap-2",
                                                                            span { class: "text-xs font-mono text-muted-foreground truncate",
                                                                                "Monitor: {monitor_label}"
                                                                            }
                                                                            StaleRelayHint { last_check_timestamp: Some(report.created_at.as_secs()) }
                                                                        }
                                                                        div { class: "flex flex-wrap gap-1.5",
                                                                            RttBadge { label: "Open".to_string(), ms: report.rtt_open }
                                                                            RttBadge { label: "Read".to_string(), ms: report.rtt_read }
                                                                            RttBadge { label: "Write".to_string(), ms: report.rtt_write }
                                                                        }
                                                                        div { class: "flex flex-wrap gap-1.5 text-xs text-muted-foreground",
                                                                            if let Some(ref nt) = report.network_type {
                                                                                span { class: "px-2 py-0.5 rounded-full bg-muted border border-border/60", "{nt}" }
                                                                            }
                                                                            for rt in &report.relay_types {
                                                                                span { key: "{rt}", class: "px-2 py-0.5 rounded-full bg-muted border border-border/60", "{rt}" }
                                                                            }
                                                                            for (val, neg) in &is_neg {
                                                                                {
                                                                                    let label = if *neg { format!("!{val}") } else { val.clone() };
                                                                                    rsx! {
                                                                                        span { key: "{label}", class: "px-2 py-0.5 rounded-full bg-muted border border-border/60", "{label}" }
                                                                                    }
                                                                                }
                                                                            }
                                                                            for gh in &report.geohashes {
                                                                                if nostrblue_protocol::places::Bounds::decode(gh).is_some() {
                                                                                    Link {
                                                                                        key: "geo-{gh}",
                                                                                        to: Route::Maps {
                                                                                            query: MapQuery::geohash(gh).with_label(&relay_url),
                                                                                        },
                                                                                        class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-blue-500/12 text-blue-600 dark:text-blue-400 border border-blue-500/20 hover:bg-blue-500/20 transition font-mono",
                                                                                        MapPinIcon { class: "w-3 h-3".to_string() }
                                                                                        "{gh}"
                                                                                    }
                                                                                }
                                                                            }
                                                                        }
                                                                        if !report.supported_nips.is_empty() {
                                                                            div { class: "flex flex-wrap gap-1",
                                                                                for nip in &report.supported_nips {
                                                                                    span { key: "nip-{nip}", class: "px-1.5 py-0.5 rounded-full text-[11px] bg-blue-500/12 text-blue-600 dark:text-blue-400 border border-blue-500/20",
                                                                                        "NIP-{nip}"
                                                                                    }
                                                                                }
                                                                            }
                                                                        }
                                                                        p { class: "text-[11px] text-muted-foreground", "Checked {created_ago}" }
                                                                    }
                                                                }
                                                            }
                                                        }
                                                    }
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
                    Some(Err(error)) => rsx! {
                        div { class: "rounded-2xl bg-destructive/10 border border-destructive/30 p-6 text-center space-y-3",
                            div { class: "w-12 h-12 rounded-full nb-orb-surface text-destructive flex items-center justify-center mx-auto",
                                AlertTriangleIcon { class: "w-5 h-5".to_string() }
                            }
                            h2 { class: "text-base font-semibold text-destructive", "Invalid relay" }
                            p { class: "text-sm text-destructive/90", "{error}" }
                        }
                    },
                    None => rsx! {
                        div { class: "space-y-4 animate-pulse",
                            div { class: "rounded-2xl border border-border/70 bg-card p-6 space-y-3",
                                div { class: "h-5 w-48 bg-muted rounded-full" }
                                div { class: "h-3.5 w-full bg-muted/70 rounded-full" }
                                div { class: "h-3.5 w-2/3 bg-muted/60 rounded-full" }
                            }
                            div { class: "rounded-2xl border border-border/70 bg-card p-6 grid sm:grid-cols-2 gap-3",
                                for idx in 0..4 {
                                    div { key: "rd-sk-{idx}", class: "h-16 rounded-xl bg-muted/60" }
                                }
                            }
                        }
                    },
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limitation_rows_only_contains_present_values() {
        let limitation = Limitation {
            max_message_length: Some(1234),
            auth_required: Some(true),
            ..Default::default()
        };

        let rows = limitation_rows(&limitation);
        assert!(rows
            .iter()
            .any(|(label, value)| label == "Max message length" && value == "1234"));
        assert!(rows
            .iter()
            .any(|(label, value)| label == "Auth required" && value == "Yes"));
        assert_eq!(rows.len(), 2);
    }

    #[test]
    fn fee_section_rows_formats_kinds_and_period() {
        let rows = fee_section_rows(&[FeeSchedule {
            amount: 10,
            unit: "msat".to_string(),
            period: Some(30),
            kinds: Some(vec![1, 7]),
        }]);

        assert_eq!(rows[0], "10 msat • period 30 • kinds 1, 7");
    }
}
