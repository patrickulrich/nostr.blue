use nostrblue_protocol::CompactSortExt;
use crate::components::icons::{
    AlertTriangleIcon, ExternalLinkIcon, GlobeIcon, InfoIcon, MapPinIcon, RefreshIcon, ShieldIcon,
};
use crate::components::rtt_badge::RttBadge;
use crate::components::stale_relay_hint::StaleRelayHint;
use crate::components::{SettingsPageHeader, SettingsSectionCard, SettingsStatusPill, SettingsTone};
use crate::hooks::{use_pinned_since, use_relay_subscription};
use crate::routes::{MapQuery, Route};
use crate::stores::{nostr_client, relay};
use crate::utils::format::{format_bytes, format_npub_short};
use crate::utils::is_valid_http_url;
use crate::utils::nips::nip66;
use crate::utils::relay::{
    build_known_relay_set, decode_relay_route_id, fetch_nip11_body, normalize_known_relay_url,
    relay_http_url,
};
use dioxus::prelude::*;
use nostrblue_ui::toast::{consume_toast, ToastOptions};
use nostr::nips::nip11::{FeeSchedule, Limitation, RelayInformationDocument};
use nostr::types::RelayUrl;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq)]
struct RelayDetailData {
    relay_url: String,
    http_url: String,
    info: Option<RelayInformationDocument>,
    stats: Option<nostr_client::RelayDisplayInfo>,
    metadata_error: Option<String>,
}

async fn fetch_nip11_document(url: &str) -> Result<RelayInformationDocument, String> {
    let body = fetch_nip11_body(url).await?;
    RelayInformationDocument::from_json(&body)
        .map_err(|e| format!("Failed to parse relay metadata: {e}"))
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

#[component]
pub fn RelayDetail(relay_id: String) -> Element {
    let toast = consume_toast();
    let mut relay_id_sig = use_signal(|| relay_id.clone());
    let mut monitor_reports = use_signal(Vec::<nip66::RelayDiscoveryData>::new);
    let mut reconnecting = use_signal(|| false);
    let mut reload_tick = use_signal(|| 0u32);

    use_effect(use_reactive(&relay_id, move |next| {
        if *relay_id_sig.peek() != next {
            relay_id_sig.set(next);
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
                                                            let next = reload_tick().wrapping_add(1);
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

                        rsx! {
                            div { class: "space-y-5",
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
                                                    "{stats.successful_connections}/{stats.connection_attempts} attempts · {(stats.success_rate * 100.0) as u8}%"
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
