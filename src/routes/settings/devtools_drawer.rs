//! Lightweight Nostr Developer Tools Drawer (`Sheet` from `crates/ui`).
//!
//! Four zero-bloat protocol inspection tabs:
//! 1. **Active Subscriptions Inspector**: live relay pool subscriptions
//!    (`client.subscriptions()`), filter summaries, connection status, and
//!    per-relay EOSE activity from `EoseTracker`.
//! 2. **NIP-19 TLV Tool**: decode `npub`, `nprofile`, `note`, `nevent`, and
//!    `naddr` (strictly rejecting `nsec1` / `ncryptsec1` before decoding or echoing).
//! 3. **Kind Explorer & Raw Event JSON Viewer**: look up any event by hex ID /
//!    `note1` / `nevent1` / `naddr1` or browse recent local DB events by kind
//!    with signature verification and pretty-printed JSON + Copy button.
//! 4. **Relay Console**: inspect connected relays, capabilities, NIP-11 summary,
//!    and run safe read-only `REQ` / NIP-45 `COUNT` diagnostics via `nostr_client`.

use crate::components::icons::{
    AlertTriangleIcon, CheckCircleIcon, CodeBracketIcon, CpuIcon, FileTextIcon, KeyIcon,
    LayersIcon, PlayIcon, RadioIcon, RefreshIcon, SearchIcon, ShieldIcon, XIcon,
};
use crate::components::{CopyButton, SettingsSectionCard, SettingsStatusPill, SettingsTone};
use crate::stores::ui::i18n::tr;
use crate::stores::{eose_tracker, nostr_client, relay};
use crate::utils::{format_bytes, format_relative_time_or};
use dioxus::prelude::*;
use nostr::nips::nip19::{FromBech32, Nip19, ToBech32};
use nostr::prelude::{Event, Filter, Kind, PublicKey, RelayUrl};
use nostrblue_protocol::CompactSortExt;
use nostrblue_ui::{use_stale_guard, Sheet, SheetContent, SheetSide};
use std::time::Duration;
use universal_time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DevToolsTab {
    Subscriptions,
    Nip19,
    KindExplorer,
    RelayConsole,
}

impl DevToolsTab {
    const ALL: [Self; 4] = [
        Self::Subscriptions,
        Self::Nip19,
        Self::KindExplorer,
        Self::RelayConsole,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Subscriptions => "Subscriptions",
            Self::Nip19 => "NIP-19 TLV",
            Self::KindExplorer => "Kind & JSON",
            Self::RelayConsole => "Relay Console",
        }
    }
}

/// Decoded public NIP-19 TLV metadata. Never holds secret key material.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedNip19Info {
    pub entity_type: &'static str,
    pub primary_hex: String,
    pub npub_or_bech32: Option<String>,
    pub kind: Option<u16>,
    pub author_hex: Option<String>,
    pub author_npub: Option<String>,
    pub d_tag: Option<String>,
    pub relays: Vec<String>,
}

/// Decode a public NIP-19 entity (`npub`, `nprofile`, `note`, `nevent`, `naddr`).
///
/// Strictly rejects private key encodings (`nsec1...`, `ncryptsec1...`, with or
/// without a `nostr:` URI prefix) BEFORE any decoding so secret key material is
/// never processed or echoed in DevTools.
pub fn inspect_nip19_input(raw: &str) -> Result<DecodedNip19Info, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Paste an npub, nprofile, note, nevent, or naddr to decode.".to_string());
    }
    let stripped = trimmed
        .strip_prefix("nostr:")
        .or_else(|| trimmed.strip_prefix("NOSTR:"))
        .unwrap_or(trimmed)
        .trim();

    let lower = stripped.to_ascii_lowercase();
    if lower.starts_with("nsec1") || lower.starts_with("ncryptsec1") {
        return Err(
            "Private keys (nsec1 / ncryptsec1) are rejected and never decoded or echoed in DevTools."
                .to_string(),
        );
    }

    match Nip19::from_bech32(stripped) {
        Ok(Nip19::Pubkey(pk)) => Ok(DecodedNip19Info {
            entity_type: "npub (Public Key)",
            primary_hex: pk.to_hex(),
            npub_or_bech32: pk.to_bech32().ok(),
            kind: None,
            author_hex: None,
            author_npub: None,
            d_tag: None,
            relays: Vec::new(),
        }),
        Ok(Nip19::Profile(profile)) => Ok(DecodedNip19Info {
            entity_type: "nprofile (Profile TLV)",
            primary_hex: profile.public_key.to_hex(),
            npub_or_bech32: profile.public_key.to_bech32().ok(),
            kind: None,
            author_hex: None,
            author_npub: None,
            d_tag: None,
            relays: profile.relays.iter().map(ToString::to_string).collect(),
        }),
        Ok(Nip19::EventId(id)) => Ok(DecodedNip19Info {
            entity_type: "note (Event ID)",
            primary_hex: id.to_hex(),
            npub_or_bech32: id.to_bech32().ok(),
            kind: None,
            author_hex: None,
            author_npub: None,
            d_tag: None,
            relays: Vec::new(),
        }),
        Ok(Nip19::Event(nevent)) => Ok(DecodedNip19Info {
            entity_type: "nevent (Event TLV)",
            primary_hex: nevent.event_id.to_hex(),
            npub_or_bech32: nevent.event_id.to_bech32().ok(),
            kind: nevent.kind.map(|k| k.as_u16()),
            author_hex: nevent.author.map(|pk| pk.to_hex()),
            author_npub: nevent.author.and_then(|pk| pk.to_bech32().ok()),
            d_tag: None,
            relays: nevent.relays.iter().map(ToString::to_string).collect(),
        }),
        Ok(Nip19::Coordinate(coord)) => Ok(DecodedNip19Info {
            entity_type: "naddr (Addressable Coordinate TLV)",
            primary_hex: format!(
                "{}:{}:{}",
                coord.coordinate.kind.as_u16(),
                coord.coordinate.public_key.to_hex(),
                coord.coordinate.identifier
            ),
            npub_or_bech32: None,
            kind: Some(coord.coordinate.kind.as_u16()),
            author_hex: Some(coord.coordinate.public_key.to_hex()),
            author_npub: coord.coordinate.public_key.to_bech32().ok(),
            d_tag: Some(coord.coordinate.identifier.clone()),
            relays: coord.relays.iter().map(ToString::to_string).collect(),
        }),
        Ok(_) => Err(
            "Private keys (nsec1 / ncryptsec1) are rejected and never decoded or echoed in DevTools."
                .to_string(),
        ),
        Err(e) => Err(format!("Could not decode NIP-19 entity: {e}")),
    }
}

/// Concise human-readable summary of a Nostr `Filter` for the Active Subscriptions Inspector.
pub fn summarize_filter(filter: &Filter) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(ref kinds) = filter.kinds
        && !kinds.is_empty()
    {
        let mut ks: Vec<u16> = kinds.iter().map(|k| k.as_u16()).collect();
        ks.sort_unstable();
        let preview: Vec<String> = ks.iter().take(6).map(|k| k.to_string()).collect();
        let suffix = if ks.len() > 6 {
            format!(" +{}", ks.len() - 6)
        } else {
            String::new()
        };
        parts.push(format!("kinds:[{}{}]", preview.join(","), suffix));
    }
    if let Some(ref authors) = filter.authors
        && !authors.is_empty()
    {
        parts.push(format!("authors:{}", authors.len()));
    }
    if let Some(ref ids) = filter.ids
        && !ids.is_empty()
    {
        parts.push(format!("ids:{}", ids.len()));
    }
    for (tag, values) in &filter.generic_tags {
        if !values.is_empty() {
            parts.push(format!("#{}:{}", tag, values.len()));
        }
    }
    if let Some(since) = filter.since {
        parts.push(format!("since:{}", since.as_secs()));
    }
    if let Some(until) = filter.until {
        parts.push(format!("until:{}", until.as_secs()));
    }
    if let Some(limit) = filter.limit {
        parts.push(format!("limit:{limit}"));
    }
    if let Some(ref q) = filter.search
        && !q.is_empty()
    {
        parts.push(format!("search:\"{}\"", q.chars().take(24).collect::<String>()));
    }
    if parts.is_empty() {
        "{}".to_string()
    } else {
        parts.join(" · ")
    }
}

/// Human-readable label for common Nostr event kinds.
pub fn kind_description(kind: u16) -> &'static str {
    match kind {
        0 => "Profile Metadata (NIP-01)",
        1 => "Short Text Note (NIP-01)",
        3 => "Contacts / Follow List (NIP-02)",
        4 => "Legacy Encrypted DM (NIP-04)",
        5 => "Event Deletion Request (NIP-09)",
        6 => "Repost (NIP-18)",
        7 => "Reaction (NIP-25)",
        16 => "Generic Repost (NIP-18)",
        20 => "Picture Moment (NIP-68)",
        62 => "Request to Vanish (NIP-62)",
        1010 => "Note Edit (Custom)",
        1059 => "Gift Wrap (NIP-59)",
        1068 => "Poll (NIP-88)",
        1111 => "Comment (NIP-22)",
        1984 => "Report (NIP-56)",
        9734 => "Zap Request (NIP-57)",
        9735 => "Zap Receipt (NIP-57)",
        10000 => "Mute List (NIP-51)",
        10001 => "Pinned Notes (NIP-51)",
        10002 => "Relay List Metadata (NIP-65)",
        10003 => "Bookmarks (NIP-51)",
        10006 => "Blocked Relays (NIP-51)",
        10007 => "Search Relays (NIP-51)",
        10012 => "Favorite Relays (NIP-51)",
        10013 => "Private Outbox Relays (NIP-37)",
        10050 => "DM Inbox Relays (NIP-17)",
        10063 => "Blossom Server List (BUD-03)",
        30000 => "Follow Sets (NIP-51)",
        30003 => "Bookmark Sets (NIP-51)",
        30023 => "Long-form Article (NIP-23)",
        30078 => "App-Specific Data (NIP-78)",
        30311 => "Live Event (NIP-53)",
        30312 => "Interactive Room / Nest (NIP-53)",
        30817 => "Custom NIP Specification",
        _ => "Nostr Event",
    }
}

const QUICK_KINDS: &[(u16, &str)] = &[
    (0, "Profile"),
    (1, "Note"),
    (3, "Contacts"),
    (7, "Reaction"),
    (9735, "Zap"),
    (10000, "Mutes"),
    (10002, "NIP-65"),
    (10003, "Bookmarks"),
    (10050, "DM Inbox"),
    (10063, "Blossom"),
    (30023, "Article"),
    (30078, "Prefs"),
];

#[derive(Clone, Debug, PartialEq)]
struct ActiveSubRelayRow {
    relay_url: String,
    status: String,
    filter_summaries: Vec<String>,
    last_activity: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
struct ActiveSubEntry {
    sub_id: String,
    relays: Vec<ActiveSubRelayRow>,
}

#[derive(Clone, Debug, PartialEq)]
struct ConsoleReqOutput {
    latency_ms: u128,
    target_label: String,
    events: Vec<Event>,
}

#[derive(Clone, Debug, PartialEq)]
struct ConsoleCountOutput {
    latency_ms: u128,
    relay_url: String,
    count: usize,
}

async fn load_active_subscriptions_snapshot() -> Vec<ActiveSubEntry> {
    let Some(client) = nostr_client::get_client() else {
        return Vec::new();
    };
    let subs = client.subscriptions().await;
    let pool_relays = client.relays().all().await;

    let mut entries: Vec<ActiveSubEntry> = Vec::with_capacity(subs.len());
    for (sub_id, relay_map) in subs {
        let mut relays: Vec<ActiveSubRelayRow> = Vec::with_capacity(relay_map.len());
        for (url, filters) in relay_map {
            let status = pool_relays
                .get(&url)
                .map(|r| format!("{:?}", r.status()))
                .unwrap_or_else(|| "Unknown".to_string());
            let filter_summaries: Vec<String> = filters.iter().map(summarize_filter).collect();
            let last_activity = eose_tracker::EoseTracker::get_last_activity(url.as_str());
            relays.push(ActiveSubRelayRow {
                relay_url: url.to_string(),
                status,
                filter_summaries,
                last_activity,
            });
        }
        relays.sort_compact_by(|a, b| a.relay_url.cmp(&b.relay_url));
        entries.push(ActiveSubEntry {
            sub_id: sub_id.to_string(),
            relays,
        });
    }
    entries.sort_compact_by(|a, b| a.sub_id.cmp(&b.sub_id));
    entries
}

/// Compact card mounted in `/settings/system` to launch the DevTools drawer.
#[component]
pub(super) fn DevToolsLauncherCard() -> Element {
    let mut drawer_open = use_signal(|| false);

    rsx! {
        SettingsSectionCard {
            title: tr("settings.devtools"),
            description: Some("Inspect active relay subscriptions, decode public NIP-19 TLVs, explore local/relay events as raw JSON, and run read-only REQ / NIP-45 COUNT diagnostics.".to_string()),
            protocol_tag: Some("NIP-01 · NIP-19 · NIP-45".to_string()),
            icon: Some(rsx! { CodeBracketIcon { class: "w-5 h-5".to_string() } }),
            tone: SettingsTone::Cyan,
            header_action: Some(rsx! {
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl bg-blue-600 hover:bg-blue-700 text-white text-xs font-semibold transition cursor-pointer",
                    onclick: move |_| drawer_open.set(true),
                    CodeBracketIcon { class: "w-3.5 h-3.5".to_string() }
                    "Open DevTools"
                }
            }),

            div { class: "grid gap-2 sm:grid-cols-2 text-xs text-muted-foreground",
                div { class: "p-3 rounded-xl bg-muted/35 border border-border/60 flex items-center gap-2",
                    LayersIcon { class: "w-4 h-4 text-blue-500 shrink-0".to_string() }
                    span { "Active Subscriptions & EOSE Inspector" }
                }
                div { class: "p-3 rounded-xl bg-muted/35 border border-border/60 flex items-center gap-2",
                    KeyIcon { class: "w-4 h-4 text-emerald-500 shrink-0".to_string() }
                    span { "NIP-19 TLV Decoder (nsec-safe)" }
                }
                div { class: "p-3 rounded-xl bg-muted/35 border border-border/60 flex items-center gap-2",
                    FileTextIcon { class: "w-4 h-4 text-violet-500 shrink-0".to_string() }
                    span { "Kind Explorer & Raw Event JSON" }
                }
                div { class: "p-3 rounded-xl bg-muted/35 border border-border/60 flex items-center gap-2",
                    RadioIcon { class: "w-4 h-4 text-cyan-500 shrink-0".to_string() }
                    span { "Read-Only Relay REQ / COUNT Console" }
                }
            }
        }

        DevToolsDrawer { open: drawer_open }
    }
}

/// Slide-over DevTools drawer usable from both Settings System and Settings Relays.
#[component]
pub(super) fn DevToolsDrawer(mut open: Signal<bool>) -> Element {
    let is_open = *open.read();
    if is_open {
        rsx! {
            DevToolsDrawerBody {
                on_close: move |_| open.set(false),
            }
        }
    } else {
        rsx! {}
    }
}

#[component]
fn DevToolsDrawerBody(on_close: EventHandler<()>) -> Element {
    let mut active_tab = use_signal(|| DevToolsTab::Subscriptions);

    // Tab 1: Active Subscriptions Inspector
    let mut subs_tick = use_signal(|| 0u32);
    let mut subs_filter = use_signal(String::new);
    let subs_resource = use_resource(move || async move {
        let _tick = *subs_tick.read();
        load_active_subscriptions_snapshot().await
    });

    // Tab 2: NIP-19 TLV Tool
    let mut nip19_input = use_signal(String::new);

    // Tab 3: Kind Explorer & Raw Event JSON Viewer
    let mut lookup_input = use_signal(String::new);
    let mut lookup_loading = use_signal(|| false);
    let mut lookup_error = use_signal(|| Option::<String>::None);
    let mut inspected_event = use_signal(|| Option::<Event>::None);
    let mut db_kind_events = use_signal(Vec::<Event>::new);
    let mut selected_browse_kind = use_signal(|| Option::<u16>::None);
    let lookup_guard = use_stale_guard();

    // Tab 4: Relay Console
    let mut console_tick = use_signal(|| 0u32);
    let relays_resource = use_resource(move || async move {
        let _tick = *console_tick.read();
        nostr_client::get_relay_display_info().await
    });
    let mut console_target = use_signal(|| "all".to_string());
    let mut console_kind = use_signal(|| "1".to_string());
    let mut console_author = use_signal(String::new);
    let mut console_limit = use_signal(|| "10".to_string());
    let mut console_running = use_signal(|| false);
    let mut console_error = use_signal(|| Option::<String>::None);
    let mut console_req_output = use_signal(|| Option::<ConsoleReqOutput>::None);
    let mut console_count_output = use_signal(|| Option::<ConsoleCountOutput>::None);
    let console_guard = use_stale_guard();

    let cur_tab = *active_tab.read();
    let nip19_trimmed = nip19_input.read().trim().to_string();
    let nip19_result = if nip19_trimmed.is_empty() {
        None
    } else {
        Some(inspect_nip19_input(&nip19_trimmed))
    };

    rsx! {
        Sheet {
            open: Some(true),
            on_open_change: move |next: bool| {
                if !next {
                    on_close.call(());
                }
            },
            SheetContent {
                side: SheetSide::Right,
                class: Some(
                    "w-full max-w-2xl p-0 bg-background border-l border-border flex flex-col h-full"
                        .to_string(),
                ),
                style: "gap: 0;",
                aria_label: "{tr(\"settings.devtools\")}",

                // Header
                div { class: "flex items-center justify-between gap-3 px-4 py-3.5 border-b border-border shrink-0",
                    div { class: "flex items-center gap-2 min-w-0",
                        div { class: "w-8 h-8 rounded-xl bg-blue-500/12 text-blue-600 dark:text-blue-400 flex items-center justify-center shrink-0",
                            CodeBracketIcon { class: "w-4 h-4".to_string() }
                        }
                        div { class: "min-w-0",
                            h3 { class: "text-sm font-semibold text-foreground truncate", "{tr(\"settings.devtools\")}" }
                            p { class: "text-[11px] text-muted-foreground truncate",
                                "Read-only subscriptions, NIP-19 TLV, event JSON & relay diagnostics"
                            }
                        }
                    }
                    button {
                        r#type: "button",
                        aria_label: "{tr(\"common.close\")}",
                        class: "p-1.5 rounded-lg hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer shrink-0",
                        onclick: move |_| on_close.call(()),
                        XIcon { class: "w-4 h-4".to_string() }
                    }
                }

                // Tab bar
                div { class: "flex items-center gap-1.5 px-4 py-2.5 border-b border-border/70 overflow-x-auto scrollbar-hide shrink-0",
                    for tab in DevToolsTab::ALL {
                        {
                            let is_active = cur_tab == tab;
                            rsx! {
                                button {
                                    key: "{tab.label()}",
                                    r#type: "button",
                                    class: if is_active {
                                        "px-3 py-1.5 rounded-xl bg-blue-500/12 text-blue-600 dark:text-blue-400 border border-blue-500/30 text-xs font-semibold transition cursor-pointer shrink-0"
                                    } else {
                                        "px-3 py-1.5 rounded-xl bg-muted/50 text-muted-foreground hover:text-foreground hover:bg-accent border border-transparent text-xs font-medium transition cursor-pointer shrink-0"
                                    },
                                    onclick: move |_| active_tab.set(tab),
                                    "{tab.label()}"
                                }
                            }
                        }
                    }
                }

                // Scrollable Body
                div { class: "flex-1 overflow-y-auto px-4 py-4 space-y-4",

                    // ── TAB 1: Active Subscriptions Inspector ──
                    if cur_tab == DevToolsTab::Subscriptions {
                        div { class: "space-y-3",
                            div { class: "flex items-center gap-2 flex-wrap",
                                div { class: "relative flex-1 min-w-44",
                                    input {
                                        class: "w-full px-3 py-1.5 rounded-xl border border-border bg-background text-foreground text-xs focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                        r#type: "text",
                                        placeholder: "Filter by sub ID, relay URL, or kind...",
                                        value: "{subs_filter}",
                                        oninput: move |evt| subs_filter.set(evt.value()),
                                    }
                                }
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                                    onclick: move |_| {
                                        let next = *subs_tick.peek() + 1;
                                        subs_tick.set(next);
                                    },
                                    RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                                    "{tr(\"common.refresh\")}"
                                }
                            }

                            match &*subs_resource.read() {
                                Some(entries) => {
                                    let query = subs_filter.read().trim().to_ascii_lowercase();
                                    let filtered: Vec<ActiveSubEntry> = entries
                                        .iter()
                                        .filter(|e| {
                                            if query.is_empty() {
                                                return true;
                                            }
                                            e.sub_id.to_ascii_lowercase().contains(&query)
                                                || e.relays.iter().any(|r| {
                                                    r.relay_url.to_ascii_lowercase().contains(&query)
                                                        || r.filter_summaries.iter().any(|f| {
                                                            f.to_ascii_lowercase().contains(&query)
                                                        })
                                                })
                                        })
                                        .cloned()
                                        .collect();
                                    rsx! {
                                        div { class: "flex items-center justify-between text-xs text-muted-foreground",
                                            span { "Showing {filtered.len()} of {entries.len()} active subscription(s)" }
                                        }
                                        if filtered.is_empty() {
                                            div { class: "py-8 rounded-xl bg-muted/35 border border-border/60 text-center text-xs text-muted-foreground",
                                                "No matching active relay subscriptions."
                                            }
                                        } else {
                                            div { class: "space-y-2.5",
                                                for entry in filtered {
                                                    div {
                                                        key: "{entry.sub_id}",
                                                        class: "p-3 rounded-xl bg-muted/35 border border-border/60 space-y-2",
                                                        div { class: "flex items-center justify-between gap-2",
                                                            span { class: "font-mono text-xs font-semibold text-foreground truncate",
                                                                "{entry.sub_id}"
                                                            }
                                                            div { class: "flex items-center gap-1.5 shrink-0",
                                                                SettingsStatusPill {
                                                                    label: format!("{} relay{}", entry.relays.len(), if entry.relays.len() == 1 { "" } else { "s" }),
                                                                    tone: SettingsTone::Neutral,
                                                                }
                                                                CopyButton {
                                                                    value: entry.sub_id.clone(),
                                                                    label: Some("Copy ID".to_string()),
                                                                }
                                                            }
                                                        }
                                                        div { class: "space-y-1.5",
                                                            for row in entry.relays {
                                                                {
                                                                    let eose_label = row
                                                                        .last_activity
                                                                        .map(|ts| format!("EOSE/act {}", format_relative_time_or(ts, "just now")))
                                                                        .unwrap_or_else(|| "No EOSE yet".to_string());
                                                                    let status_cls = if row.status == "Connected" {
                                                                        "text-emerald-600 dark:text-emerald-400"
                                                                    } else {
                                                                        "text-muted-foreground"
                                                                    };
                                                                    rsx! {
                                                                        div {
                                                                            key: "{entry.sub_id}-{row.relay_url}",
                                                                            class: "p-2 rounded-lg bg-background border border-border/50 space-y-1 text-[11px]",
                                                                            div { class: "flex items-center justify-between gap-2 flex-wrap",
                                                                                span { class: "font-mono text-foreground truncate", "{row.relay_url}" }
                                                                                div { class: "flex items-center gap-2 shrink-0",
                                                                                    span { class: "font-medium {status_cls}", "{row.status}" }
                                                                                    span { class: "text-muted-foreground tabular-nums", "{eose_label}" }
                                                                                }
                                                                            }
                                                                            for (f_idx, f_summary) in row.filter_summaries.iter().enumerate() {
                                                                                div {
                                                                                    key: "{f_idx}-{f_summary}",
                                                                                    class: "font-mono text-[10px] text-muted-foreground break-all",
                                                                                    "{f_summary}"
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
                                None => rsx! {
                                    div { class: "py-8 text-center text-xs text-muted-foreground",
                                        "Loading active subscriptions..."
                                    }
                                },
                            }
                        }
                    }

                    // ── TAB 2: NIP-19 TLV Tool ──
                    if cur_tab == DevToolsTab::Nip19 {
                        div { class: "space-y-3",
                            div { class: "p-3 rounded-xl bg-muted/35 border border-border/60 text-xs text-muted-foreground flex items-start gap-2",
                                ShieldIcon { class: "w-4 h-4 text-emerald-500 shrink-0 mt-0.5".to_string() }
                                span {
                                    "Inspect public NIP-19 entities (npub, nprofile, note, nevent, naddr). Private keys (nsec1 / ncryptsec1) are strictly blocked and never echoed."
                                }
                            }
                            textarea {
                                class: "w-full min-h-24 p-3 rounded-xl border border-border bg-background text-foreground font-mono text-xs focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                placeholder: "Paste npub1..., nprofile1..., note1..., nevent1..., or naddr1... (optional nostr: prefix)",
                                value: "{nip19_input}",
                                oninput: move |evt| nip19_input.set(evt.value()),
                            }
                            if let Some(res) = nip19_result {
                                match res {
                                    Ok(decoded) => rsx! {
                                        div { class: "p-4 rounded-xl bg-muted/35 border border-border/60 space-y-2.5 text-xs",
                                            div { class: "flex items-center justify-between gap-2",
                                                SettingsStatusPill {
                                                    label: decoded.entity_type.to_string(),
                                                    tone: SettingsTone::Primary,
                                                }
                                                CopyButton {
                                                    value: decoded.primary_hex.clone(),
                                                    label: Some("Copy Hex".to_string()),
                                                }
                                            }
                                            div { class: "space-y-1",
                                                div { class: "text-[11px] font-semibold text-muted-foreground", "Primary ID / Coordinate" }
                                                div { class: "font-mono break-all text-foreground bg-background p-2 rounded-lg border border-border/50",
                                                    "{decoded.primary_hex}"
                                                }
                                            }
                                            if let Some(ref bech32) = decoded.npub_or_bech32 {
                                                div { class: "space-y-1",
                                                    div { class: "flex items-center justify-between gap-2",
                                                        span { class: "text-[11px] font-semibold text-muted-foreground", "Canonical Bech32" }
                                                        CopyButton {
                                                            value: bech32.clone(),
                                                            label: Some("Copy Bech32".to_string()),
                                                        }
                                                    }
                                                    div { class: "font-mono break-all text-foreground bg-background p-2 rounded-lg border border-border/50",
                                                        "{bech32}"
                                                    }
                                                }
                                            }
                                            if let Some(kind_num) = decoded.kind {
                                                div { class: "flex items-center justify-between gap-2",
                                                    span { class: "text-muted-foreground", "Kind" }
                                                    span { class: "font-mono font-semibold text-foreground",
                                                        "{kind_num} ({kind_description(kind_num)})"
                                                    }
                                                }
                                            }
                                            if let Some(ref author) = decoded.author_hex {
                                                div { class: "space-y-1",
                                                    div { class: "text-[11px] font-semibold text-muted-foreground", "Author Pubkey (hex)" }
                                                    div { class: "font-mono break-all text-foreground bg-background p-2 rounded-lg border border-border/50",
                                                        "{author}"
                                                    }
                                                    if let Some(ref npub) = decoded.author_npub {
                                                        div { class: "font-mono break-all text-[11px] text-muted-foreground",
                                                            "{npub}"
                                                        }
                                                    }
                                                }
                                            }
                                            if let Some(ref d_tag) = decoded.d_tag {
                                                div { class: "space-y-1",
                                                    div { class: "text-[11px] font-semibold text-muted-foreground", "Identifier (d-tag)" }
                                                    div { class: "font-mono break-all text-foreground bg-background p-2 rounded-lg border border-border/50",
                                                        "{d_tag}"
                                                    }
                                                }
                                            }
                                            if !decoded.relays.is_empty() {
                                                div { class: "space-y-1",
                                                    div { class: "text-[11px] font-semibold text-muted-foreground",
                                                        "Relay Hints ({decoded.relays.len()})"
                                                    }
                                                    div { class: "space-y-1",
                                                        for r in decoded.relays {
                                                            div {
                                                                key: "{r}",
                                                                class: "font-mono text-[11px] text-foreground bg-background px-2.5 py-1.5 rounded-lg border border-border/50 break-all",
                                                                "{r}"
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    },
                                    Err(err) => rsx! {
                                        div { class: "p-3.5 rounded-xl bg-destructive/10 border border-destructive/25 text-destructive text-xs flex items-center gap-2",
                                            AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                            span { "{err}" }
                                        }
                                    },
                                }
                            }
                        }
                    }

                    // ── TAB 3: Kind Explorer & Raw Event JSON Viewer ──
                    if cur_tab == DevToolsTab::KindExplorer {
                        div { class: "space-y-3",
                            div { class: "flex items-center gap-2",
                                input {
                                    class: "flex-1 px-3 py-2 rounded-xl border border-border bg-background text-foreground font-mono text-xs focus:outline-hidden focus:ring-2 focus:ring-blue-500/40",
                                    r#type: "text",
                                    placeholder: "Event hex ID, note1..., nevent1..., or naddr1...",
                                    value: "{lookup_input}",
                                    oninput: move |evt| lookup_input.set(evt.value()),
                                }
                                button {
                                    r#type: "button",
                                    disabled: *lookup_loading.read() || lookup_input.read().trim().is_empty(),
                                    class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl bg-blue-600 hover:bg-blue-700 text-white text-xs font-semibold transition disabled:opacity-50 cursor-pointer shrink-0",
                                    onclick: move |_| {
                                        let query = lookup_input.peek().trim().to_string();
                                        if query.is_empty() {
                                            return;
                                        }
                                        let token = lookup_guard.bump();
                                        lookup_loading.set(true);
                                        lookup_error.set(None);
                                        spawn(async move {
                                            let res = nostr_client::fetch_event_by_id(
                                                &query,
                                                nostr_client::FetchProfile::Ui,
                                            )
                                            .await;
                                            if lookup_guard.is_stale(token) {
                                                return;
                                            }
                                            match res {
                                                Ok(Some(located)) => {
                                                    inspected_event.set(Some(located.event));
                                                }
                                                Ok(None) => {
                                                    inspected_event.set(None);
                                                    lookup_error.set(Some(
                                                        "Event not found in local database or connected relays.".to_string(),
                                                    ));
                                                }
                                                Err(e) => {
                                                    inspected_event.set(None);
                                                    lookup_error.set(Some(format!("Lookup failed: {e}")));
                                                }
                                            }
                                            lookup_loading.set(false);
                                        });
                                    },
                                    SearchIcon { class: "w-3.5 h-3.5".to_string() }
                                    if *lookup_loading.read() { "{tr(\"common.loading\")}" } else { "Inspect" }
                                }
                            }

                            // Quick DB Kind Explorer chips
                            div { class: "space-y-1.5",
                                div { class: "text-[11px] font-semibold text-muted-foreground",
                                    "Browse recent local DB events by kind:"
                                }
                                div { class: "flex flex-wrap gap-1.5",
                                    for (k, short_label) in QUICK_KINDS.iter().copied() {
                                        {
                                            let is_sel = *selected_browse_kind.read() == Some(k);
                                            rsx! {
                                                button {
                                                    key: "qk-{k}",
                                                    r#type: "button",
                                                    class: if is_sel {
                                                        "px-2.5 py-1 rounded-lg bg-blue-500/12 text-blue-600 dark:text-blue-400 border border-blue-500/30 text-[11px] font-semibold cursor-pointer"
                                                    } else {
                                                        "px-2.5 py-1 rounded-lg bg-muted/50 hover:bg-accent text-muted-foreground hover:text-foreground border border-border/50 text-[11px] font-medium cursor-pointer"
                                                    },
                                                    onclick: move |_| {
                                                        selected_browse_kind.set(Some(k));
                                                        let token = lookup_guard.bump();
                                                        lookup_error.set(None);
                                                        spawn(async move {
                                                            let filter = Filter::new().kind(Kind::from(k)).limit(10);
                                                            match nostr_client::query_db(filter).await {
                                                                Ok(mut evs) => {
                                                                    if lookup_guard.is_stale(token) {
                                                                        return;
                                                                    }
                                                                    evs.sort_compact_by(|a, b| b.created_at.cmp(&a.created_at));
                                                                    if let Some(first) = evs.first().cloned() {
                                                                        inspected_event.set(Some(first));
                                                                    }
                                                                    db_kind_events.set(evs);
                                                                }
                                                                Err(e) => {
                                                                    if !lookup_guard.is_stale(token) {
                                                                        lookup_error.set(Some(e));
                                                                    }
                                                                }
                                                            }
                                                        });
                                                    },
                                                    "{k} · {short_label}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            if !db_kind_events.read().is_empty() {
                                div { class: "space-y-1 max-h-36 overflow-y-auto pr-1",
                                    for ev in db_kind_events.read().iter() {
                                        {
                                            let ev_clone = ev.clone();
                                            let id_hex = ev.id.to_hex();
                                            let short_id = &id_hex[..10.min(id_hex.len())];
                                            let preview: String = ev.content.chars().take(48).collect();
                                            let rel = format_relative_time_or(ev.created_at.as_secs(), "just now");
                                            rsx! {
                                                button {
                                                    key: "dbev-{id_hex}",
                                                    r#type: "button",
                                                    class: "w-full text-left px-2.5 py-1.5 rounded-lg bg-muted/35 hover:bg-accent border border-border/50 flex items-center justify-between gap-2 text-[11px] cursor-pointer",
                                                    onclick: move |_| inspected_event.set(Some(ev_clone.clone())),
                                                    span { class: "font-mono text-foreground shrink-0", "{short_id}…" }
                                                    span { class: "text-muted-foreground truncate flex-1", "{preview}" }
                                                    span { class: "text-muted-foreground tabular-nums shrink-0", "{rel}" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            if let Some(ref err) = *lookup_error.read() {
                                div { class: "p-3 rounded-xl bg-destructive/10 border border-destructive/25 text-destructive text-xs flex items-center gap-2",
                                    AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                    span { "{err}" }
                                }
                            }

                            if let Some(ref ev) = *inspected_event.read() {
                                {
                                    let sig_ok = ev.verify().is_ok();
                                    let kind_u16 = ev.kind.as_u16();
                                    let pretty_json = serde_json::to_string_pretty(ev)
                                        .unwrap_or_else(|_| "{}".to_string());
                                    rsx! {
                                        div { class: "p-3.5 rounded-xl bg-muted/35 border border-border/60 space-y-2.5",
                                            div { class: "flex items-center justify-between gap-2 flex-wrap",
                                                div { class: "flex items-center gap-1.5 flex-wrap",
                                                    SettingsStatusPill {
                                                        label: format!("kind {kind_u16} · {}", kind_description(kind_u16)),
                                                        tone: SettingsTone::Primary,
                                                    }
                                                    SettingsStatusPill {
                                                        label: if sig_ok { "Sig valid".to_string() } else { "Sig invalid".to_string() },
                                                        tone: if sig_ok { SettingsTone::Emerald } else { SettingsTone::Destructive },
                                                    }
                                                    span { class: "text-[11px] text-muted-foreground tabular-nums",
                                                        "{ev.tags.len()} tags"
                                                    }
                                                }
                                                CopyButton {
                                                    value: pretty_json.clone(),
                                                    label: Some("Copy JSON".to_string()),
                                                }
                                            }
                                            pre { class: "p-3 rounded-xl bg-background border border-border/60 text-[11px] font-mono text-foreground overflow-x-auto max-h-96 overflow-y-auto whitespace-pre",
                                                "{pretty_json}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // ── TAB 4: Relay Console ──
                    if cur_tab == DevToolsTab::RelayConsole {
                        div { class: "space-y-4",
                            // Connected relay capabilities + NIP-11 summary
                            div { class: "space-y-2",
                                div { class: "flex items-center justify-between gap-2",
                                    span { class: "text-xs font-semibold text-foreground", "Connected Pool & NIP-11 Summary" }
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium text-foreground transition cursor-pointer",
                                        onclick: move |_| {
                                            let next = *console_tick.peek() + 1;
                                            console_tick.set(next);
                                        },
                                        RefreshIcon { class: "w-3 h-3".to_string() }
                                        "{tr(\"common.refresh\")}"
                                    }
                                }
                                match &*relays_resource.read() {
                                    Some(infos) if !infos.is_empty() => rsx! {
                                        div { class: "space-y-1.5 max-h-52 overflow-y-auto pr-1",
                                            for info in infos.iter() {
                                                {
                                                    let nip11 = relay::nip11_info::lookup(&info.url);
                                                    let nips_label = nip11
                                                        .as_ref()
                                                        .and_then(|d| d.supported_nips.as_ref())
                                                        .map(|nips| {
                                                            let preview: Vec<String> = nips.iter().take(10).map(|n| n.to_string()).collect();
                                                            format!("NIPs: {}{}", preview.join(","), if nips.len() > 10 { "…" } else { "" })
                                                        })
                                                        .unwrap_or_else(|| "NIP-11 not cached".to_string());
                                                    let url_for_pick = info.url.clone();
                                                    rsx! {
                                                        div {
                                                            key: "rc-{info.url}",
                                                            class: "p-2.5 rounded-xl bg-muted/35 border border-border/60 space-y-1 text-[11px]",
                                                            div { class: "flex items-center justify-between gap-2",
                                                                button {
                                                                    r#type: "button",
                                                                    title: "Select for REQ / COUNT console",
                                                                    class: "font-mono text-foreground hover:text-blue-600 dark:hover:text-blue-400 truncate text-left cursor-pointer",
                                                                    onclick: move |_| console_target.set(url_for_pick.clone()),
                                                                    "{info.url}"
                                                                }
                                                                div { class: "flex items-center gap-1 shrink-0",
                                                                    if info.has_read {
                                                                        span { class: "px-1.5 py-0.5 rounded bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 text-[10px] font-semibold", "R" }
                                                                    }
                                                                    if info.has_write {
                                                                        span { class: "px-1.5 py-0.5 rounded bg-blue-500/12 text-blue-700 dark:text-blue-300 text-[10px] font-semibold", "W" }
                                                                    }
                                                                    if info.is_gossip {
                                                                        span { class: "px-1.5 py-0.5 rounded bg-violet-500/12 text-violet-700 dark:text-violet-300 text-[10px] font-semibold", "G" }
                                                                    }
                                                                    span { class: "text-muted-foreground", "{info.status_str()}" }
                                                                }
                                                            }
                                                            div { class: "flex items-center justify-between gap-2 text-[10px] text-muted-foreground tabular-nums flex-wrap",
                                                                span { "{nips_label}" }
                                                                span { "In {format_bytes(info.bytes_received)} · Out {format_bytes(info.bytes_sent)}" }
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    },
                                    Some(_) => rsx! {
                                        div { class: "py-4 text-center text-xs text-muted-foreground", "No relays in pool." }
                                    },
                                    None => rsx! {
                                        div { class: "py-4 text-center text-xs text-muted-foreground", "Loading relays..." }
                                    },
                                }
                            }

                            // Safe Read-Only REQ / COUNT Runner
                            div { class: "p-3.5 rounded-xl bg-muted/35 border border-border/60 space-y-3",
                                div { class: "flex items-center gap-1.5 text-xs font-semibold text-foreground",
                                    CpuIcon { class: "w-4 h-4 text-cyan-500 shrink-0".to_string() }
                                    span { "Read-Only REQ / NIP-45 COUNT Diagnostic" }
                                }
                                div { class: "grid gap-2 sm:grid-cols-2",
                                    div { class: "space-y-1 sm:col-span-2",
                                        label { class: "text-[11px] text-muted-foreground", "Target Relay" }
                                        select {
                                            class: "w-full px-3 py-1.5 rounded-xl border border-border bg-background text-foreground font-mono text-xs focus:outline-hidden",
                                            value: "{console_target}",
                                            onchange: move |evt| console_target.set(evt.value()),
                                            option { value: "all", "All connected READ relays (REQ only)" }
                                            if let Some(infos) = &*relays_resource.read() {
                                                for info in infos.iter() {
                                                    option {
                                                        key: "opt-{info.url}",
                                                        value: "{info.url}",
                                                        "{info.url} ({info.status_str()})"
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    div { class: "space-y-1",
                                        label { class: "text-[11px] text-muted-foreground", "Kind (optional)" }
                                        input {
                                            class: "w-full px-3 py-1.5 rounded-xl border border-border bg-background text-foreground font-mono text-xs",
                                            r#type: "number",
                                            min: "0",
                                            max: "65535",
                                            placeholder: "1",
                                            value: "{console_kind}",
                                            oninput: move |evt| console_kind.set(evt.value()),
                                        }
                                    }
                                    div { class: "space-y-1",
                                        label { class: "text-[11px] text-muted-foreground", "Limit (1–50)" }
                                        input {
                                            class: "w-full px-3 py-1.5 rounded-xl border border-border bg-background text-foreground font-mono text-xs",
                                            r#type: "number",
                                            min: "1",
                                            max: "50",
                                            value: "{console_limit}",
                                            oninput: move |evt| console_limit.set(evt.value()),
                                        }
                                    }
                                    div { class: "space-y-1 sm:col-span-2",
                                        label { class: "text-[11px] text-muted-foreground", "Author pubkey (optional hex or npub)" }
                                        input {
                                            class: "w-full px-3 py-1.5 rounded-xl border border-border bg-background text-foreground font-mono text-xs",
                                            r#type: "text",
                                            placeholder: "Optional hex pubkey or npub1...",
                                            value: "{console_author}",
                                            oninput: move |evt| console_author.set(evt.value()),
                                        }
                                    }
                                }
                                div { class: "flex items-center gap-2 flex-wrap",
                                    button {
                                        r#type: "button",
                                        disabled: *console_running.read(),
                                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl bg-blue-600 hover:bg-blue-700 text-white text-xs font-semibold transition disabled:opacity-50 cursor-pointer",
                                        onclick: move |_| {
                                            let target_sel = console_target.peek().clone();
                                            let kind_raw = console_kind.peek().trim().to_string();
                                            let author_raw = console_author.peek().trim().to_string();
                                            let limit_val = console_limit
                                                .peek()
                                                .trim()
                                                .parse::<usize>()
                                                .unwrap_or(10)
                                                .clamp(1, 50);

                                            let mut filter = Filter::new().limit(limit_val);
                                            if !kind_raw.is_empty() {
                                                match kind_raw.parse::<u16>() {
                                                    Ok(k) => filter = filter.kind(Kind::from(k)),
                                                    Err(_) => {
                                                        console_error.set(Some("Invalid kind number (expected 0–65535)".to_string()));
                                                        return;
                                                    }
                                                }
                                            }
                                            if !author_raw.is_empty() {
                                                match PublicKey::parse(&author_raw) {
                                                    Ok(pk) => filter = filter.author(pk),
                                                    Err(e) => {
                                                        console_error.set(Some(format!("Invalid author pubkey: {e}")));
                                                        return;
                                                    }
                                                }
                                            }

                                            let token = console_guard.bump();
                                            console_running.set(true);
                                            console_error.set(None);
                                            console_count_output.set(None);
                                            console_req_output.set(None);

                                            spawn(async move {
                                                let Some(client) = nostr_client::get_client() else {
                                                    if !console_guard.is_stale(token) {
                                                        console_error.set(Some("Client not initialized".to_string()));
                                                        console_running.set(false);
                                                    }
                                                    return;
                                                };
                                                let started = Instant::now();
                                                let (target, label) = if target_sel == "all" {
                                                    (
                                                        nostr_client::FetchTarget::Auto(vec![filter]),
                                                        "All connected READ relays".to_string(),
                                                    )
                                                } else {
                                                    match RelayUrl::parse(&target_sel) {
                                                        Ok(u) => (
                                                            nostr_client::FetchTarget::Targeted(vec![(u, vec![filter])]),
                                                            target_sel,
                                                        ),
                                                        Err(e) => {
                                                            if !console_guard.is_stale(token) {
                                                                console_error.set(Some(format!("Invalid relay URL: {e}")));
                                                                console_running.set(false);
                                                            }
                                                            return;
                                                        }
                                                    }
                                                };
                                                let res = nostr_client::fetch_with_client(
                                                    &client,
                                                    target,
                                                    nostr_client::FetchProfile::Fast,
                                                )
                                                .await;
                                                if console_guard.is_stale(token) {
                                                    return;
                                                }
                                                let latency_ms = started.elapsed().as_millis();
                                                match res {
                                                    Ok(mut events) => {
                                                        events.sort_compact_by(|a, b| b.created_at.cmp(&a.created_at));
                                                        console_req_output.set(Some(ConsoleReqOutput {
                                                            latency_ms,
                                                            target_label: label,
                                                            events,
                                                        }));
                                                    }
                                                    Err(e) => console_error.set(Some(format!("REQ failed: {e}"))),
                                                }
                                                console_running.set(false);
                                            });
                                        },
                                        PlayIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Run REQ"
                                    }
                                    button {
                                        r#type: "button",
                                        disabled: *console_running.read(),
                                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-semibold text-foreground transition disabled:opacity-50 cursor-pointer",
                                        onclick: move |_| {
                                            let target_sel = console_target.peek().clone();
                                            if target_sel == "all" {
                                                console_error.set(Some(
                                                    "Select a specific relay from the list to run NIP-45 COUNT.".to_string(),
                                                ));
                                                return;
                                            }
                                            let kind_raw = console_kind.peek().trim().to_string();
                                            let author_raw = console_author.peek().trim().to_string();
                                            let mut filter = Filter::new();
                                            if !kind_raw.is_empty() {
                                                match kind_raw.parse::<u16>() {
                                                    Ok(k) => filter = filter.kind(Kind::from(k)),
                                                    Err(_) => {
                                                        console_error.set(Some("Invalid kind number (expected 0–65535)".to_string()));
                                                        return;
                                                    }
                                                }
                                            }
                                            if !author_raw.is_empty() {
                                                match PublicKey::parse(&author_raw) {
                                                    Ok(pk) => filter = filter.author(pk),
                                                    Err(e) => {
                                                        console_error.set(Some(format!("Invalid author pubkey: {e}")));
                                                        return;
                                                    }
                                                }
                                            }

                                            let token = console_guard.bump();
                                            console_running.set(true);
                                            console_error.set(None);
                                            console_req_output.set(None);
                                            console_count_output.set(None);

                                            spawn(async move {
                                                let Some(client) = nostr_client::get_client() else {
                                                    if !console_guard.is_stale(token) {
                                                        console_error.set(Some("Client not initialized".to_string()));
                                                        console_running.set(false);
                                                    }
                                                    return;
                                                };
                                                let Ok(url) = RelayUrl::parse(&target_sel) else {
                                                    if !console_guard.is_stale(token) {
                                                        console_error.set(Some("Invalid target relay URL".to_string()));
                                                        console_running.set(false);
                                                    }
                                                    return;
                                                };
                                                let started = Instant::now();
                                                let res = match client.relay(&url).await {
                                                    Ok(Some(r)) => r
                                                        .count_events(filter, Duration::from_secs(4))
                                                        .await
                                                        .map_err(|e| e.to_string()),
                                                    Ok(None) => Err("Relay is not in the active pool".to_string()),
                                                    Err(e) => Err(e.to_string()),
                                                };
                                                if console_guard.is_stale(token) {
                                                    return;
                                                }
                                                let latency_ms = started.elapsed().as_millis();
                                                match res {
                                                    Ok(count) => console_count_output.set(Some(ConsoleCountOutput {
                                                        latency_ms,
                                                        relay_url: target_sel,
                                                        count,
                                                    })),
                                                    Err(e) => console_error.set(Some(format!(
                                                        "NIP-45 COUNT failed (relay may not support NIP-45): {e}"
                                                    ))),
                                                }
                                                console_running.set(false);
                                            });
                                        },
                                        "Run COUNT (NIP-45)"
                                    }
                                }
                            }

                            if let Some(ref err) = *console_error.read() {
                                div { class: "p-3 rounded-xl bg-destructive/10 border border-destructive/25 text-destructive text-xs flex items-center gap-2",
                                    AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                    span { "{err}" }
                                }
                            }

                            if let Some(ref cout) = *console_count_output.read() {
                                div { class: "p-3.5 rounded-xl bg-emerald-500/10 border border-emerald-500/25 text-xs flex items-center justify-between gap-2 flex-wrap",
                                    div { class: "flex items-center gap-1.5 font-semibold text-emerald-700 dark:text-emerald-300",
                                        CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                        span { "COUNT = {cout.count}" }
                                    }
                                    span { class: "font-mono text-[11px] text-muted-foreground",
                                        "{cout.relay_url} · {cout.latency_ms} ms"
                                    }
                                }
                            }

                            if let Some(ref rout) = *console_req_output.read() {
                                div { class: "space-y-2",
                                    div { class: "flex items-center justify-between text-xs text-muted-foreground",
                                        span { "Returned {rout.events.len()} event(s) from {rout.target_label}" }
                                        span { class: "tabular-nums font-mono", "{rout.latency_ms} ms" }
                                    }
                                    for ev in rout.events.iter().take(20) {
                                        {
                                            let ev_for_inspect = ev.clone();
                                            let id_hex = ev.id.to_hex();
                                            let short_id = &id_hex[..10.min(id_hex.len())];
                                            let preview: String = ev.content.chars().take(72).collect();
                                            rsx! {
                                                div {
                                                    key: "reqev-{id_hex}",
                                                    class: "p-2.5 rounded-xl bg-muted/35 border border-border/60 flex items-center justify-between gap-2 text-[11px]",
                                                    div { class: "min-w-0 flex-1 space-y-0.5",
                                                        div { class: "flex items-center gap-2 font-mono",
                                                            span { class: "font-semibold text-foreground", "kind {ev.kind.as_u16()}" }
                                                            span { class: "text-muted-foreground", "{short_id}…" }
                                                        }
                                                        if !preview.is_empty() {
                                                            div { class: "text-muted-foreground truncate", "{preview}" }
                                                        }
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        class: "px-2 py-1 rounded-lg border border-border bg-background hover:bg-accent text-[11px] font-medium text-foreground cursor-pointer shrink-0",
                                                        onclick: move |_| {
                                                            inspected_event.set(Some(ev_for_inspect.clone()));
                                                            active_tab.set(DevToolsTab::KindExplorer);
                                                        },
                                                        "View JSON"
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent};
    use nostr::key::Keys;
    use nostr::nips::nip01::Coordinate;
    use nostr::nips::nip19::{Nip19Coordinate, Nip19Event, Nip19Profile};

    #[test]
    fn inspect_nip19_rejects_private_keys_without_echoing() {
        let keys = Keys::generate();
        let nsec = keys.secret_key().to_bech32().expect("nsec");

        let err1 = inspect_nip19_input(&nsec).expect_err("nsec must be rejected");
        assert!(err1.contains("nsec1"));
        assert!(!err1.contains(&nsec));

        let prefixed = format!("nostr:{nsec}");
        let err2 = inspect_nip19_input(&prefixed).expect_err("nostr:nsec must be rejected");
        assert!(!err2.contains(&nsec));

        let fake_ncrypt = "ncryptsec1qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq";
        let err3 = inspect_nip19_input(fake_ncrypt).expect_err("ncryptsec must be rejected");
        assert!(!err3.contains(fake_ncrypt));
    }

    #[test]
    fn inspect_nip19_decodes_public_tlv_entities() {
        let keys = Keys::generate();
        let pk = keys.public_key();
        let relay = RelayUrl::parse("wss://relay.example.com").unwrap();

        let npub = pk.to_bech32().unwrap();
        let decoded_npub = inspect_nip19_input(&npub).expect("npub");
        assert_eq!(decoded_npub.primary_hex, pk.to_hex());
        assert!(decoded_npub.relays.is_empty());

        let nprofile = Nip19Profile::new(pk, [relay.clone()]).to_bech32().unwrap();
        let decoded_prof = inspect_nip19_input(&format!("nostr:{nprofile}")).expect("nprofile");
        assert_eq!(decoded_prof.primary_hex, pk.to_hex());
        assert_eq!(decoded_prof.relays, vec!["wss://relay.example.com"]);

        let ev = EventBuilder::new(Kind::TextNote, "hi")
            .finalize(&keys)
            .unwrap();
        let nevent = Nip19Event::new(ev.id)
            .author(pk)
            .kind(Kind::TextNote)
            .relays([relay.clone()])
            .to_bech32()
            .unwrap();
        let decoded_ev = inspect_nip19_input(&nevent).expect("nevent");
        assert_eq!(decoded_ev.primary_hex, ev.id.to_hex());
        assert_eq!(decoded_ev.kind, Some(1));
        assert_eq!(decoded_ev.author_hex.as_deref(), Some(pk.to_hex().as_str()));
        assert_eq!(decoded_ev.relays, vec!["wss://relay.example.com"]);

        let coord = Coordinate::new(Kind::LongFormTextNote, pk).identifier("hello-world");
        let naddr = Nip19Coordinate::new(coord, [relay]).to_bech32().unwrap();
        let decoded_coord = inspect_nip19_input(&naddr).expect("naddr");
        assert_eq!(decoded_coord.kind, Some(30023));
        assert_eq!(decoded_coord.d_tag.as_deref(), Some("hello-world"));
        assert_eq!(decoded_coord.relays, vec!["wss://relay.example.com"]);
    }

    #[test]
    fn summarize_filter_formats_kinds_authors_and_limit() {
        let keys = Keys::generate();
        let f = Filter::new()
            .author(keys.public_key())
            .kinds([Kind::TextNote, Kind::Reaction])
            .limit(25);
        let s = summarize_filter(&f);
        assert!(s.contains("kinds:[1,7]"));
        assert!(s.contains("authors:1"));
        assert!(s.contains("limit:25"));
    }
}
