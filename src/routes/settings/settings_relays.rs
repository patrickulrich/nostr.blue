//! Relay Management Settings Page (`/settings/relays`).
//!
//! Organizes all 12 relay lists + NIP-42 Relay Auth persistence into 6 crisp tabs
//! inside [`SettingsShell`]:
//! 1. **Core (NIP-65 & DM)**: General Relays (kind 10002) + DM Inbox Relays (kind 10050)
//! 2. **Discovery & Search**: Search (10007), Indexer (10086, private), Favorite/Feed (10012)
//! 3. **Private & Outbox**: Private Outbox (10013), Proxy (10087), Trusted (10089), Broadcast (10088 + local)
//! 4. **Blocked & Local**: Blocked Relays (10006) + Local Relays (device-only)
//! 5. **NIP-42 Auth**: Persisted per-relay AUTH allow/deny decisions (`auth_coordinator`)
//! 6. **Live Pool**: Read-only live connection health, bandwidth, and success rates
//!
//! Unsaved changes surface a sticky bottom action bar (`Discard` / `Publish Relay Lists`)
//! while preserving the pristine `RelayEditSnapshot` guard against background overwrites.

use super::catalog::SettingsCategory;
use super::devtools_drawer::DevToolsDrawer;
use super::list_backup_section::ListConflictAlertBanner;
use super::shell::SettingsShell;
use crate::components::icons::{
    AlertTriangleIcon, CheckCircleIcon, CodeBracketIcon, GlobeIcon, LockIcon, MailIcon, PlayIcon,
    RadioIcon, RefreshIcon, SearchIcon, ShieldIcon, TrashIcon, XCircleIcon, XIcon,
};
use crate::components::{
    RelayDisplayName, RelayUrlInput, SettingsSectionCard, SettingsStatusPill, SettingsTone,
};
use crate::routes::relay_detail::RelayCheckupPanel;
use crate::routes::settings::relay_explainers::{section_hint, RelaySectionKind, SectionExplainer};
use crate::routes::Route;
use crate::stores::relay::auth_coordinator::{self, PersistedAuthDecision};
use crate::stores::{auth_store, nostr_client, relay};
use crate::utils::format_bytes;
use crate::utils::relay::{build_known_relay_set, normalize_known_relay_url};
use dioxus::prelude::*;
use nostrblue_ui::{Modal, ModalAnchor, ModalBody, ModalFooter, ModalSize};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RelayTab {
    Core,
    Discovery,
    Private,
    BlockedLocal,
    Auth,
    LivePool,
}

impl RelayTab {
    const ALL: [Self; 6] = [
        Self::Core,
        Self::Discovery,
        Self::Private,
        Self::BlockedLocal,
        Self::Auth,
        Self::LivePool,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Core => "Core (NIP-65 & DM)",
            Self::Discovery => "Discovery & Search",
            Self::Private => "Private & Outbox",
            Self::BlockedLocal => "Blocked & Local",
            Self::Auth => "NIP-42 Auth",
            Self::LivePool => "Live Pool",
        }
    }
}

/// Pristine snapshot of the local relay edit signals, captured once at mount
/// and refreshed after publish or immediate local/broadcast persists.
#[derive(Default, Clone, PartialEq)]
struct RelayEditSnapshot {
    general: Vec<relay::RelayConfig>,
    dm: Vec<String>,
    search: Vec<String>,
    blocked: Vec<String>,
    local: Vec<String>,
    broadcast: Vec<String>,
    indexer: Vec<String>,
    outbox: Vec<String>,
    favorite: Vec<String>,
    proxy: Vec<String>,
    trusted: Vec<String>,
}

fn status_dot_class(status: &str) -> &'static str {
    match status {
        "Connected" => "w-2 h-2 rounded-full bg-emerald-500 shrink-0",
        "Connecting" | "Pending" => "w-2 h-2 rounded-full bg-amber-500 animate-pulse shrink-0",
        "Sleeping" | "Initialized" => "w-2 h-2 rounded-full bg-sky-500/70 shrink-0",
        "Disconnected" | "Terminated" | "Banned" | "Shutdown" => {
            "w-2 h-2 rounded-full bg-destructive/75 shrink-0"
        }
        _ => "w-2 h-2 rounded-full bg-muted-foreground/45 shrink-0",
    }
}

fn status_text_class(status: &str) -> &'static str {
    match status {
        "Connected" => "text-emerald-600 dark:text-emerald-400 font-medium",
        "Connecting" | "Pending" => "text-amber-600 dark:text-amber-400 font-medium",
        "Sleeping" | "Initialized" => "text-sky-600 dark:text-sky-400 font-medium",
        "Disconnected" | "Terminated" | "Banned" | "Shutdown" => "text-destructive/90 font-medium",
        _ => "text-muted-foreground",
    }
}

#[component]
fn RelayStatusLine(
    stats: Option<relay::RelayDisplayInfo>,
    #[props(default = false)] show_success_rate: bool,
) -> Element {
    match stats {
        Some(info) => {
            let status = info.status_str();
            let tooltip = match status {
                "Sleeping" => "In relay pool — sleeping while idle and wakes automatically on the next request",
                "Connected" => "Actively connected in relay pool",
                "Connecting" | "Pending" => "Establishing WebSocket connection",
                _ => "Current relay pool status",
            };
            rsx! {
                div { class: "flex items-center gap-3 text-[11px] text-muted-foreground tabular-nums flex-wrap",
                    span {
                        class: "inline-flex items-center gap-1.5 {status_text_class(status)}",
                        title: "{tooltip}",
                        span { class: "{status_dot_class(status)}" }
                        "{status}"
                    }
                    span { "In {format_bytes(info.bytes_received)}" }
                    span { "Out {format_bytes(info.bytes_sent)}" }
                    if show_success_rate && info.connection_attempts > 0 {
                        span { "{info.success_rate as u8}% ok" }
                    }
                }
            }
        }
        None => rsx! {
            div { class: "flex items-center gap-1.5 text-[11px] text-muted-foreground/80",
                title: "This relay is saved in your list and connects on demand when needed (or after publishing edits)",
                span { class: "w-2 h-2 rounded-full bg-muted-foreground/35 shrink-0" }
                span { "Idle · Not in active pool" }
            }
        },
    }
}

#[component]
fn RunCheckupButton(url: String, mut checkup_relay_url: Signal<Option<String>>) -> Element {
    rsx! {
        button {
            r#type: "button",
            title: "Run 3-client relay health checkup",
            aria_label: "Run Checkup",
            class: "inline-flex items-center gap-1 px-2 py-1 rounded-lg border border-border/70 bg-background hover:bg-accent text-muted-foreground hover:text-foreground text-[11px] font-medium transition cursor-pointer shrink-0",
            onclick: move |_| checkup_relay_url.set(Some(url.clone())),
            PlayIcon { class: "w-3 h-3".to_string() }
            span { class: "hidden sm:inline", "Checkup" }
        }
    }
}

#[component]
pub fn SettingsRelays() -> Element {
    let auth = auth_store::AUTH_STATE.read();
    let mut active_tab = use_signal(|| RelayTab::Core);
    let mut auth_decisions_tick = use_signal(|| 0u32);
    let mut pool_refresh_tick = use_signal(|| 0u32);
    let mut checkup_relay_url = use_signal(|| None::<String>);
    let mut devtools_open = use_signal(|| false);

    let mut general_relays = use_signal(|| {
        relay::USER_RELAY_METADATA
            .peek()
            .as_ref()
            .map(|m| m.relays.clone())
            .unwrap_or_else(relay::default_relays)
    });
    let mut dm_relays = use_signal(|| {
        relay::USER_RELAY_METADATA
            .peek()
            .as_ref()
            .map(|m| m.dm_relays.clone())
            .unwrap_or_else(relay::default_dm_relays)
    });
    let mut search_relays = use_signal(|| relay::SEARCH_RELAYS.peek().clone());
    let mut blocked_relays = use_signal(|| relay::BLOCKED_RELAYS.peek().clone());
    let mut local_relays = use_signal(|| relay::LOCAL_RELAYS.peek().clone());
    let mut broadcast_relays = use_signal(|| relay::BROADCAST_RELAYS.peek().clone());
    let new_general_relay = use_signal(String::new);
    let new_dm_relay = use_signal(String::new);
    let new_search_relay = use_signal(String::new);
    let new_blocked_relay = use_signal(String::new);
    let new_local_relay = use_signal(String::new);
    let new_broadcast_relay = use_signal(String::new);
    let general_error = use_signal(|| None::<String>);
    let dm_error = use_signal(|| None::<String>);
    let search_error = use_signal(|| None::<String>);
    let blocked_error = use_signal(|| None::<String>);
    let local_error = use_signal(|| None::<String>);
    let mut broadcast_error = use_signal(|| None::<String>);
    let mut indexer_relays = use_signal(|| relay::INDEXER_RELAYS.peek().clone());
    let mut outbox_relays = use_signal(|| relay::OUTBOX_RELAYS.peek().clone());
    let mut favorite_relays = use_signal(|| relay::FAVORITE_RELAYS.peek().clone());
    let mut proxy_relays = use_signal(|| relay::PROXY_RELAYS.peek().clone());
    let mut trusted_relays = use_signal(|| relay::TRUSTED_RELAYS.peek().clone());
    let new_indexer_relay = use_signal(String::new);
    let new_outbox_relay = use_signal(String::new);
    let new_favorite_relay = use_signal(String::new);
    let new_proxy_relay = use_signal(String::new);
    let new_trusted_relay = use_signal(String::new);
    let indexer_error = use_signal(|| None::<String>);
    let outbox_error = use_signal(|| None::<String>);
    let favorite_error = use_signal(|| None::<String>);
    let proxy_error = use_signal(|| None::<String>);
    let trusted_error = use_signal(|| None::<String>);
    let mut save_status = use_signal(|| None::<(bool, String)>);
    let mut publishing = use_signal(|| false);

    let mut baseline = use_hook(|| {
        Signal::new(RelayEditSnapshot {
            general: general_relays.peek().clone(),
            dm: dm_relays.peek().clone(),
            search: search_relays.peek().clone(),
            blocked: blocked_relays.peek().clone(),
            local: local_relays.peek().clone(),
            broadcast: broadcast_relays.peek().clone(),
            indexer: indexer_relays.peek().clone(),
            outbox: outbox_relays.peek().clone(),
            favorite: favorite_relays.peek().clone(),
            proxy: proxy_relays.peek().clone(),
            trusted: trusted_relays.peek().clone(),
        })
    });

    let has_unpublished_edits_peek = move || {
        let b = baseline.peek();
        *general_relays.peek() != b.general
            || *dm_relays.peek() != b.dm
            || *search_relays.peek() != b.search
            || *blocked_relays.peek() != b.blocked
            || *local_relays.peek() != b.local
            || *broadcast_relays.peek() != b.broadcast
            || *indexer_relays.peek() != b.indexer
            || *outbox_relays.peek() != b.outbox
            || *favorite_relays.peek() != b.favorite
            || *proxy_relays.peek() != b.proxy
            || *trusted_relays.peek() != b.trusted
    };

    let is_dirty = {
        let b = baseline.read();
        *general_relays.read() != b.general
            || *dm_relays.read() != b.dm
            || *search_relays.read() != b.search
            || *blocked_relays.read() != b.blocked
            || *indexer_relays.read() != b.indexer
            || *outbox_relays.read() != b.outbox
            || *favorite_relays.read() != b.favorite
            || *proxy_relays.read() != b.proxy
            || *trusted_relays.read() != b.trusted
    };

    let refresh_nip11_docs = move || {
        let mut row_urls: Vec<String> = Vec::new();
        row_urls.extend(general_relays.read().iter().map(|r| r.url.clone()));
        row_urls.extend(dm_relays.read().iter().cloned());
        row_urls.extend(search_relays.read().iter().cloned());
        row_urls.extend(blocked_relays.read().iter().cloned());
        row_urls.extend(local_relays.read().iter().cloned());
        row_urls.extend(broadcast_relays.read().iter().cloned());
        row_urls.extend(indexer_relays.read().iter().cloned());
        row_urls.extend(outbox_relays.read().iter().cloned());
        row_urls.extend(favorite_relays.read().iter().cloned());
        row_urls.extend(proxy_relays.read().iter().cloned());
        row_urls.extend(trusted_relays.read().iter().cloned());
        relay::nip11_info::ensure_nip11_for(row_urls);
    };

    use_effect(move || {
        if has_unpublished_edits_peek() {
            refresh_nip11_docs();
            return;
        }
        if let Some(metadata) = relay::USER_RELAY_METADATA.read().as_ref() {
            if *general_relays.peek() != metadata.relays {
                general_relays.set(metadata.relays.clone());
            }
            if *dm_relays.peek() != metadata.dm_relays {
                dm_relays.set(metadata.dm_relays.clone());
            }
        }
        macro_rules! sync_list {
            ($global:expr, $local:expr) => {
                let v = $global.read();
                if *$local.peek() != *v {
                    $local.set(v.clone());
                }
            };
        }
        sync_list!(relay::SEARCH_RELAYS, search_relays);
        sync_list!(relay::BLOCKED_RELAYS, blocked_relays);
        sync_list!(relay::LOCAL_RELAYS, local_relays);
        sync_list!(relay::BROADCAST_RELAYS, broadcast_relays);
        sync_list!(relay::INDEXER_RELAYS, indexer_relays);
        sync_list!(relay::OUTBOX_RELAYS, outbox_relays);
        sync_list!(relay::FAVORITE_RELAYS, favorite_relays);
        sync_list!(relay::PROXY_RELAYS, proxy_relays);
        sync_list!(relay::TRUSTED_RELAYS, trusted_relays);

        baseline.set(RelayEditSnapshot {
            general: general_relays.peek().clone(),
            dm: dm_relays.peek().clone(),
            search: search_relays.peek().clone(),
            blocked: blocked_relays.peek().clone(),
            local: local_relays.peek().clone(),
            broadcast: broadcast_relays.peek().clone(),
            indexer: indexer_relays.peek().clone(),
            outbox: outbox_relays.peek().clone(),
            favorite: favorite_relays.peek().clone(),
            proxy: proxy_relays.peek().clone(),
            trusted: trusted_relays.peek().clone(),
        });
        refresh_nip11_docs();
    });

    let connection_info = use_resource(move || async move {
        let _initialized = *nostr_client::CLIENT_INITIALIZED.read();
        let _user_relays = *relay::USER_RELAYS_APPLIED.read();
        let _meta_ts = relay::USER_RELAY_METADATA
            .read()
            .as_ref()
            .map(|m| (m.updated_at, m.dm_relays_updated_at));
        let _tick = *pool_refresh_tick.read();
        nostr_client::get_relay_display_info().await
    });
    let stats_map = use_memo(move || {
        connection_info
            .read()
            .as_ref()
            .map(|infos| {
                infos
                    .iter()
                    .map(|info| (normalize_known_relay_url(&info.url), info.clone()))
                    .collect::<HashMap<_, _>>()
            })
            .unwrap_or_default()
    });
    let lookup_stats = move |url: &str| {
        let norm = normalize_known_relay_url(url);
        stats_map.read().get(&norm).cloned()
    };

    let mut suggestions_seeded = use_signal(|| false);
    use_effect(move || {
        if *suggestions_seeded.read() {
            return;
        }
        if let Some(infos) = connection_info.read().as_ref() {
            suggestions_seeded.set(true);
            relay::suggestions::seed_base_suggestions(infos);
            relay::suggestions::spawn_nip66_suggestions_fetch();
        }
    });

    let relay_detail_route = |url: &str| Route::RelayDetail {
        relay_id: crate::utils::relay::encode_relay_route_id(url),
    };
    let known_relays = use_memo(move || build_known_relay_set(connection_info.read().as_deref()));
    let can_open_relay_detail = |url: &str| {
        !relay::is_relay_blocked(url)
            && known_relays
                .read()
                .contains(&normalize_known_relay_url(url))
    };

    let mut remove_general_relay = move |index: usize| {
        let mut relays = general_relays.write();
        if index < relays.len() {
            relays.remove(index);
        }
    };
    let mut toggle_relay_read = move |index: usize| {
        let mut relays = general_relays.write();
        if let Some(relay) = relays.get_mut(index) {
            relay.read = !relay.read;
        }
    };
    let mut toggle_relay_write = move |index: usize| {
        let mut relays = general_relays.write();
        if let Some(relay) = relays.get_mut(index) {
            relay.write = !relay.write;
        }
    };
    let mut remove_dm_relay = move |index: usize| {
        let mut relays = dm_relays.write();
        if index < relays.len() {
            relays.remove(index);
        }
    };
    let mut remove_search_relay = move |index: usize| {
        let mut relays = search_relays.write();
        if index < relays.len() {
            relays.remove(index);
        }
    };
    let mut remove_blocked_relay = move |index: usize| {
        let mut relays = blocked_relays.write();
        if index < relays.len() {
            relays.remove(index);
        }
    };
    let mut remove_local_relay = move |index: usize| {
        let mut relays = local_relays.write();
        if index < relays.len() {
            relays.remove(index);
            relay::save_local_relays(&relays);
            *relay::LOCAL_RELAYS.write() = relays.clone();
            baseline.with_mut(|b| b.local = relays.clone());
        }
    };
    let mut remove_broadcast_relay = move |index: usize| {
        let mut relays = broadcast_relays.read().clone();
        if index < relays.len() {
            relays.remove(index);
            match relay::save_broadcast_relays(&relays) {
                Ok(()) => {
                    broadcast_relays.set(relays.clone());
                    *relay::BROADCAST_RELAYS.write() = relays.clone();
                    baseline.with_mut(|b| b.broadcast = relays.clone());
                    broadcast_error.set(None);
                }
                Err(e) => broadcast_error.set(Some(e)),
            }
        }
    };
    let mut remove_indexer_relay = move |index: usize| {
        let mut relays = indexer_relays.write();
        if index < relays.len() {
            relays.remove(index);
        }
    };
    let mut remove_outbox_relay = move |index: usize| {
        let mut relays = outbox_relays.write();
        if index < relays.len() {
            relays.remove(index);
        }
    };
    let mut remove_favorite_relay = move |index: usize| {
        let mut relays = favorite_relays.write();
        if index < relays.len() {
            relays.remove(index);
        }
    };
    let mut remove_proxy_relay = move |index: usize| {
        let mut relays = proxy_relays.write();
        if index < relays.len() {
            relays.remove(index);
        }
    };
    let mut remove_trusted_relay = move |index: usize| {
        let mut relays = trusted_relays.write();
        if index < relays.len() {
            relays.remove(index);
        }
    };

    let discard_changes = move |_| {
        let b = baseline.peek().clone();
        general_relays.set(b.general);
        dm_relays.set(b.dm);
        search_relays.set(b.search);
        blocked_relays.set(b.blocked);
        indexer_relays.set(b.indexer);
        outbox_relays.set(b.outbox);
        favorite_relays.set(b.favorite);
        proxy_relays.set(b.proxy);
        trusted_relays.set(b.trusted);
        save_status.set(None);
    };

    let publish_relay_lists = move |_| {
        if *publishing.read() {
            return;
        }
        publishing.set(true);
        let general = general_relays.read().clone();
        let dm = dm_relays.read().clone();
        let search = search_relays.read().clone();
        let blocked = blocked_relays.read().clone();
        let indexer = indexer_relays.read().clone();
        let outbox = outbox_relays.read().clone();
        let favorites = favorite_relays.read().clone();
        let proxy = proxy_relays.read().clone();
        let trusted = trusted_relays.read().clone();
        let broadcast = broadcast_relays.read().clone();
        spawn(async move {
            save_status.set(Some((true, "Publishing relay lists...".to_string())));
            let client = match nostr_client::get_client() {
                Some(c) => c,
                None => {
                    save_status.set(Some((false, "Client not initialized".to_string())));
                    publishing.set(false);
                    return;
                }
            };
            if let Err(e) = relay::publish_relay_list(general.clone(), client.clone()).await {
                save_status.set(Some((false, format!("Failed to publish general relays: {e}"))));
                publishing.set(false);
                return;
            }
            if let Err(e) = relay::publish_dm_relay_list(dm.clone(), client.clone()).await {
                save_status.set(Some((false, format!("Failed to publish DM relays: {e}"))));
                publishing.set(false);
                return;
            }
            if let Err(e) = relay::publish_search_relays(search.clone(), client.clone()).await {
                save_status.set(Some((false, format!("Failed to publish search relays: {e}"))));
                publishing.set(false);
                return;
            }
            if let Err(e) = relay::publish_blocked_relays(blocked.clone(), client.clone()).await {
                save_status.set(Some((false, format!("Failed to publish blocked relays: {e}"))));
                publishing.set(false);
                return;
            }
            if !indexer.is_empty()
                && let Err(e) = relay::publish_indexer_relays(indexer.clone(), client.clone()).await
            {
                log::warn!("Failed to publish indexer relays: {}", e);
            }
            if !outbox.is_empty()
                && let Err(e) = relay::publish_outbox_relays(outbox.clone(), client.clone()).await
            {
                log::warn!("Failed to publish outbox relays: {}", e);
            }
            if let Err(e) = relay::publish_favorite_relays(favorites.clone(), client.clone()).await
            {
                log::warn!("Failed to publish favorite relays: {}", e);
            }
            if !proxy.is_empty()
                && let Err(e) = relay::publish_proxy_relays(proxy.clone(), client.clone()).await
            {
                log::warn!("Failed to publish proxy relays: {}", e);
            }
            if !trusted.is_empty()
                && let Err(e) = relay::publish_trusted_relays(trusted.clone(), client.clone()).await
            {
                log::warn!("Failed to publish trusted relays: {}", e);
            }
            if !broadcast.is_empty()
                && let Err(e) =
                    relay::publish_broadcast_relays(broadcast.clone(), client.clone()).await
            {
                log::warn!("Failed to publish broadcast relays: {}", e);
            }
            {
                let mut metadata = relay::USER_RELAY_METADATA.write();
                let now_secs = crate::platform::timestamp::now_secs();
                *metadata = Some(relay::RelayListMetadata {
                    relays: general,
                    dm_relays: dm,
                    updated_at: now_secs,
                    dm_relays_updated_at: now_secs,
                });
            }
            let has_search_relays = !search.is_empty();
            relay::set_search_relays_user_configured(has_search_relays);
            *relay::SEARCH_RELAYS.write() = search;
            *relay::BLOCKED_RELAYS.write() = blocked;
            *relay::INDEXER_RELAYS.write() = indexer;
            *relay::OUTBOX_RELAYS.write() = outbox;
            let has_favorite_relays = !favorites.is_empty();
            relay::set_favorite_relays_user_configured(has_favorite_relays);
            *relay::FAVORITE_RELAYS.write() = favorites;
            *relay::PROXY_RELAYS.write() = proxy;
            *relay::TRUSTED_RELAYS.write() = trusted;
            crate::services::admission_policy::refresh_relay_mirrors();
            relay::persistence::persist_public_relay_lists();
            if let Ok(pk) = nostr_client::get_cached_pubkey() {
                relay::persistence::persist_list_mirror(
                    &pk,
                    "broadcast",
                    &relay::BROADCAST_RELAYS.read(),
                );
            }
            relay::nip65::reconcile_indexer_pool(client.clone()).await;
            baseline.with_mut(|b| {
                b.general = general_relays.read().clone();
                b.dm = dm_relays.read().clone();
                b.search = search_relays.read().clone();
                b.blocked = blocked_relays.read().clone();
                b.indexer = indexer_relays.read().clone();
                b.outbox = outbox_relays.read().clone();
                b.favorite = favorite_relays.read().clone();
                b.proxy = proxy_relays.read().clone();
                b.trusted = trusted_relays.read().clone();
            });
            crate::services::search_relays::invalidate_search_relay_cache().await;
            let next_tick = *pool_refresh_tick.peek() + 1;
            pool_refresh_tick.set(next_tick);
            save_status.set(Some((true, "Relay lists published to Nostr".to_string())));
            crate::platform::timer::sleep_ms(3000).await;
            save_status.set(None);
            publishing.set(false);
        });
    };

    let _auth_tick = *auth_decisions_tick.read();
    let persisted_auth = auth_coordinator::list_persisted_decisions();
    let connected_count = connection_info
        .read()
        .as_ref()
        .map(|list| list.iter().filter(|r| r.status_str() == "Connected").count())
        .unwrap_or(0);

    let cur_tab = *active_tab.read();

    rsx! {
        SettingsShell {
            active_category: SettingsCategory::RelaysPrivacy,
            page_title: "Relay Management".to_string(),
            page_subtitle: Some("NIP-65 outbox/inbox, DM relays, NIP-42 auth rules, and live pool".to_string()),
            wide_content: true,
            header_right: Some(rsx! {
                div { class: "flex items-center gap-2",
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-foreground text-xs font-semibold transition cursor-pointer",
                        onclick: move |_| devtools_open.set(true),
                        CodeBracketIcon { class: "w-3.5 h-3.5".to_string() }
                        "DevTools"
                    }
                    Link {
                        to: Route::RelayExplorer {},
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl bg-blue-500/12 hover:bg-blue-500/20 text-blue-600 dark:text-blue-400 text-xs font-semibold transition",
                        GlobeIcon { class: "w-3.5 h-3.5".to_string() }
                        "Explore"
                    }
                }
            }),

            ListConflictAlertBanner {}

            // Sub-navigation switch between Relays & Privacy
            div { class: "flex items-center justify-between gap-3 flex-wrap",
                div { class: "inline-flex p-1 rounded-xl bg-muted/60 border border-border/60 gap-1",
                    Link {
                        to: Route::SettingsRelays {},
                        class: "px-3.5 py-1.5 rounded-lg bg-background text-foreground shadow-2xs text-xs font-semibold transition",
                        "Relay Management"
                    }
                    Link {
                        to: Route::SettingsPrivacy {},
                        class: "px-3.5 py-1.5 rounded-lg text-muted-foreground hover:text-foreground text-xs font-medium transition",
                        "Privacy & Network"
                    }
                }
                if auth.is_authenticated {
                    button {
                        r#type: "button",
                        disabled: *publishing.read(),
                        class: "inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-xs font-semibold transition disabled:opacity-50 cursor-pointer",
                        onclick: publish_relay_lists,
                        RefreshIcon {
                            class: if *publishing.read() {
                                "w-3.5 h-3.5 animate-spin".to_string()
                            } else {
                                "w-3.5 h-3.5".to_string()
                            },
                        }
                        if *publishing.read() { "Publishing..." } else { "Publish Relay Lists" }
                    }
                }
            }

            // 6-Tab Relay Workbench Bar
            div { class: "overflow-x-auto scrollbar-hide -mx-1 px-1",
                div { class: "inline-flex items-center gap-1.5 min-w-max border-b border-border/70 pb-2",
                    for tab in RelayTab::ALL {
                        {
                            let is_active = cur_tab == tab;
                            let count_hint: Option<usize> = match tab {
                                RelayTab::Core => Some(general_relays.read().len() + dm_relays.read().len()),
                                RelayTab::Discovery => Some(search_relays.read().len() + indexer_relays.read().len() + favorite_relays.read().len()),
                                RelayTab::Private => Some(outbox_relays.read().len() + proxy_relays.read().len() + trusted_relays.read().len() + broadcast_relays.read().len()),
                                RelayTab::BlockedLocal => Some(blocked_relays.read().len() + local_relays.read().len()),
                                RelayTab::Auth => Some(persisted_auth.len()),
                                RelayTab::LivePool => Some(connected_count),
                            };
                            let btn_cls = if is_active {
                                "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl bg-blue-500/12 text-blue-600 dark:text-blue-400 border border-blue-500/25 text-xs font-semibold transition cursor-pointer"
                            } else {
                                "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl bg-muted/50 text-muted-foreground hover:text-foreground hover:bg-accent border border-transparent text-xs font-medium transition cursor-pointer"
                            };
                            rsx! {
                                button {
                                    key: "{tab.label()}",
                                    r#type: "button",
                                    class: "{btn_cls}",
                                    onclick: move |_| active_tab.set(tab),
                                    span { "{tab.label()}" }
                                    if let Some(c) = count_hint {
                                        if c > 0 {
                                            span { class: "px-1.5 py-0.2 rounded-full bg-background/80 text-[10px] tabular-nums",
                                                "{c}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if !auth.is_authenticated && !matches!(cur_tab, RelayTab::Auth | RelayTab::LivePool) {
                div { class: "rounded-2xl border border-amber-500/30 bg-amber-500/10 p-5 text-center text-sm text-amber-800 dark:text-amber-200",
                    "Sign in to customize and publish your Nostr relay lists. You can inspect NIP-42 Auth rules and the Live Pool without signing in."
                }
            }

            // ── TAB 1: Core (NIP-65 General & NIP-17 DM Inbox) ──
            if cur_tab == RelayTab::Core && auth.is_authenticated {
                SettingsSectionCard {
                    title: "General Relays".to_string(),
                    description: Some(section_hint(RelaySectionKind::General).to_string()),
                    protocol_tag: Some("NIP-65 · kind 10002".to_string()),
                    icon: Some(rsx! { RadioIcon { class: "w-5 h-5".to_string() } }),
                    tone: SettingsTone::Cyan,
                    header_action: Some(rsx! {
                        button {
                            r#type: "button",
                            class: "text-xs font-medium text-blue-600 dark:text-blue-400 hover:underline cursor-pointer",
                            onclick: move |_| {
                                relay::reset_general_relays_to_default();
                                general_relays.set(relay::default_relays());
                            },
                            "Reset defaults"
                        }
                    }),

                    SectionExplainer { kind: RelaySectionKind::General }
                    div { class: "space-y-2",
                        for (index, relay_config) in general_relays.read().iter().enumerate() {
                            {
                                let url = relay_config.url.clone();
                                let stats = lookup_stats(&url);
                                rsx! {
                                    div {
                                        key: "{url}",
                                        class: "p-3 rounded-xl bg-muted/35 border border-border/60 space-y-1.5",
                                        div { class: "flex items-center justify-between gap-2",
                                            div { class: "flex items-center gap-2 min-w-0 flex-1",
                                                if can_open_relay_detail(&url) {
                                                    Link {
                                                        to: relay_detail_route(&url),
                                                        class: "text-sm text-foreground hover:underline break-all min-w-0",
                                                        RelayDisplayName { url: url.clone() }
                                                    }
                                                } else {
                                                    RelayDisplayName { url: url.clone() }
                                                }
                                            }
                                            div { class: "flex items-center gap-1.5 shrink-0",
                                                RunCheckupButton { url: url.clone(), checkup_relay_url }
                                                button {
                                                    r#type: "button",
                                                    title: "Toggle Read (Inbox)",
                                                    class: if relay_config.read {
                                                        "px-2 py-1 rounded-lg bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 border border-emerald-500/30 text-xs font-semibold cursor-pointer"
                                                    } else {
                                                        "px-2 py-1 rounded-lg bg-muted text-muted-foreground border border-transparent text-xs font-medium cursor-pointer"
                                                    },
                                                    onclick: move |_| toggle_relay_read(index),
                                                    "R"
                                                }
                                                button {
                                                    r#type: "button",
                                                    title: "Toggle Write (Outbox)",
                                                    class: if relay_config.write {
                                                        "px-2 py-1 rounded-lg bg-blue-500/15 text-blue-700 dark:text-blue-300 border border-blue-500/30 text-xs font-semibold cursor-pointer"
                                                    } else {
                                                        "px-2 py-1 rounded-lg bg-muted text-muted-foreground border border-transparent text-xs font-medium cursor-pointer"
                                                    },
                                                    onclick: move |_| toggle_relay_write(index),
                                                    "W"
                                                }
                                                button {
                                                    r#type: "button",
                                                    aria_label: "Remove relay",
                                                    class: "p-1.5 rounded-lg text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer",
                                                    onclick: move |_| remove_general_relay(index),
                                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                                }
                                            }
                                        }
                                        RelayStatusLine { stats, show_success_rate: true }
                                    }
                                }
                            }
                        }
                    }
                    RelayUrlInput {
                        text: new_general_relay,
                        error: general_error,
                        existing: general_relays.read().iter().map(|r| r.url.clone()).collect::<Vec<_>>(),
                        placeholder: "wss://relay.example.com",
                        on_add: move |url: String| {
                            general_relays.write().push(relay::RelayConfig {
                                url: url.clone(),
                                read: true,
                                write: true,
                            });
                            relay::nip11_info::ensure_nip11_for(vec![url]);
                        },
                    }
                }

                SettingsSectionCard {
                    title: "DM Inbox Relays".to_string(),
                    description: Some(section_hint(RelaySectionKind::DmInbox).to_string()),
                    protocol_tag: Some("NIP-17 · kind 10050".to_string()),
                    icon: Some(rsx! { MailIcon { class: "w-5 h-5".to_string() } }),
                    tone: SettingsTone::Primary,
                    header_action: Some(rsx! {
                        button {
                            r#type: "button",
                            class: "text-xs font-medium text-blue-600 dark:text-blue-400 hover:underline cursor-pointer",
                            onclick: move |_| {
                                relay::reset_dm_relays_to_default();
                                dm_relays.set(relay::default_dm_relays());
                            },
                            "Reset defaults"
                        }
                    }),

                    SectionExplainer { kind: RelaySectionKind::DmInbox }
                    div { class: "space-y-2",
                        for (index, url) in dm_relays.read().iter().enumerate() {
                            {
                                let url_clone = url.clone();
                                let stats = lookup_stats(&url_clone);
                                rsx! {
                                    div {
                                        key: "{url_clone}",
                                        class: "p-3 rounded-xl bg-muted/35 border border-border/60 space-y-1.5",
                                        div { class: "flex items-center justify-between gap-2",
                                            div { class: "flex items-center gap-2 min-w-0 flex-1",
                                                MailIcon { class: "w-4 h-4 text-blue-500 shrink-0".to_string() }
                                                if can_open_relay_detail(&url_clone) {
                                                    Link {
                                                        to: relay_detail_route(&url_clone),
                                                        class: "text-sm text-foreground hover:underline break-all min-w-0",
                                                        RelayDisplayName { url: url_clone.clone() }
                                                    }
                                                } else {
                                                    RelayDisplayName { url: url_clone.clone() }
                                                }
                                            }
                                            div { class: "flex items-center gap-1.5 shrink-0",
                                                RunCheckupButton { url: url_clone.clone(), checkup_relay_url }
                                                button {
                                                    r#type: "button",
                                                    aria_label: "Remove DM relay",
                                                    class: "p-1.5 rounded-lg text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer",
                                                    onclick: move |_| remove_dm_relay(index),
                                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                                }
                                            }
                                        }
                                        RelayStatusLine { stats }
                                    }
                                }
                            }
                        }
                    }
                    RelayUrlInput {
                        text: new_dm_relay,
                        error: dm_error,
                        existing: dm_relays.read().clone(),
                        placeholder: "wss://relay.example.com",
                        on_add: move |url: String| {
                            dm_relays.write().push(url.clone());
                            relay::nip11_info::ensure_nip11_for(vec![url]);
                        },
                    }
                }
            }

            // ── TAB 2: Discovery & Search (Search 10007, Indexer 10086, Favorite 10012) ──
            if cur_tab == RelayTab::Discovery && auth.is_authenticated {
                SettingsSectionCard {
                    title: "Search Relays".to_string(),
                    description: Some(section_hint(RelaySectionKind::Search).to_string()),
                    protocol_tag: Some("NIP-51 · kind 10007".to_string()),
                    icon: Some(rsx! { SearchIcon { class: "w-5 h-5".to_string() } }),
                    tone: SettingsTone::Primary,
                    header_action: Some(rsx! {
                        button {
                            r#type: "button",
                            class: "text-xs font-medium text-blue-600 dark:text-blue-400 hover:underline cursor-pointer",
                            onclick: move |_| search_relays.set(relay::default_search_relays()),
                            "Reset defaults"
                        }
                    }),

                    SectionExplainer { kind: RelaySectionKind::Search }
                    {
                        let brainstorm_norm = normalize_known_relay_url(
                            crate::services::brainstorm::DEFAULT_SEARCH_RELAY,
                        );
                        let has_brainstorm = search_relays
                            .read()
                            .iter()
                            .any(|u| normalize_known_relay_url(u) == brainstorm_norm);
                        rsx! {
                            if !has_brainstorm {
                                div { class: "p-3.5 rounded-xl border border-blue-500/25 bg-blue-500/[0.06] flex items-center justify-between gap-3",
                                    div { class: "min-w-0",
                                        div { class: "text-xs font-semibold text-foreground",
                                            "Recommended: Brainstorm Web-of-Trust Search"
                                        }
                                        p { class: "text-xs text-muted-foreground mt-0.5",
                                            "Ranks NIP-50 search results through GrapeRank Web of Trust (wss://search.brainstorm.world)."
                                        }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "shrink-0 px-3 py-1.5 rounded-xl text-xs font-semibold bg-blue-500 hover:bg-blue-600 text-white transition cursor-pointer",
                                        onclick: move |_| {
                                            let url = "wss://search.brainstorm.world".to_string();
                                            let norm = normalize_known_relay_url(&url);
                                            let mut list = search_relays.write();
                                            if !list.iter().any(|u| normalize_known_relay_url(u) == norm) {
                                                list.insert(0, url.clone());
                                            }
                                            drop(list);
                                            relay::nip11_info::ensure_nip11_for(vec![url]);
                                        },
                                        "Add"
                                    }
                                }
                            }
                        }
                    }
                    div { class: "space-y-2",
                        for (index, url) in search_relays.read().iter().enumerate() {
                            {
                                let url_clone = url.clone();
                                let stats = lookup_stats(&url_clone);
                                rsx! {
                                    div {
                                        key: "{url_clone}",
                                        class: "p-3 rounded-xl bg-muted/35 border border-border/60 space-y-1.5",
                                        div { class: "flex items-center justify-between gap-2",
                                            div { class: "flex items-center gap-2 min-w-0 flex-1",
                                                SearchIcon { class: "w-4 h-4 text-blue-500 shrink-0".to_string() }
                                                if can_open_relay_detail(&url_clone) {
                                                    Link {
                                                        to: relay_detail_route(&url_clone),
                                                        class: "text-sm text-foreground hover:underline break-all min-w-0",
                                                        RelayDisplayName { url: url_clone.clone() }
                                                    }
                                                } else {
                                                    RelayDisplayName { url: url_clone.clone() }
                                                }
                                            }
                                            div { class: "flex items-center gap-1.5 shrink-0",
                                                RunCheckupButton { url: url_clone.clone(), checkup_relay_url }
                                                button {
                                                    r#type: "button",
                                                    aria_label: "Remove search relay",
                                                    class: "p-1.5 rounded-lg text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer",
                                                    onclick: move |_| remove_search_relay(index),
                                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                                }
                                            }
                                        }
                                        RelayStatusLine { stats }
                                    }
                                }
                            }
                        }
                    }
                    RelayUrlInput {
                        text: new_search_relay,
                        error: search_error,
                        existing: search_relays.read().clone(),
                        placeholder: "wss://search.brainstorm.world",
                        on_add: move |url: String| {
                            search_relays.write().push(url.clone());
                            relay::nip11_info::ensure_nip11_for(vec![url]);
                        },
                    }
                }

                SettingsSectionCard {
                    title: "Indexer Relays".to_string(),
                    description: Some(section_hint(RelaySectionKind::Indexer).to_string()),
                    protocol_tag: Some("kind 10086 · Private".to_string()),
                    icon: Some(rsx! { RadioIcon { class: "w-5 h-5".to_string() } }),
                    tone: SettingsTone::Amber,
                    header_action: Some(rsx! {
                        button {
                            r#type: "button",
                            class: "text-xs font-medium text-blue-600 dark:text-blue-400 hover:underline cursor-pointer",
                            onclick: move |_| indexer_relays.set(relay::default_indexer_relays()),
                            "Reset defaults"
                        }
                    }),

                    SectionExplainer { kind: RelaySectionKind::Indexer }
                    div { class: "space-y-2",
                        for (index, url) in indexer_relays.read().iter().enumerate() {
                            {
                                let url_clone = url.clone();
                                let stats = lookup_stats(&url_clone);
                                rsx! {
                                    div {
                                        key: "{url_clone}",
                                        class: "p-3 rounded-xl bg-muted/35 border border-border/60 space-y-1.5",
                                        div { class: "flex items-center justify-between gap-2",
                                            div { class: "flex items-center gap-2 min-w-0 flex-1",
                                                RadioIcon { class: "w-4 h-4 text-amber-500 shrink-0".to_string() }
                                                if can_open_relay_detail(&url_clone) {
                                                    Link {
                                                        to: relay_detail_route(&url_clone),
                                                        class: "text-sm text-foreground hover:underline break-all min-w-0",
                                                        RelayDisplayName { url: url_clone.clone() }
                                                    }
                                                } else {
                                                    RelayDisplayName { url: url_clone.clone() }
                                                }
                                            }
                                            div { class: "flex items-center gap-1.5 shrink-0",
                                                RunCheckupButton { url: url_clone.clone(), checkup_relay_url }
                                                button {
                                                    r#type: "button",
                                                    aria_label: "Remove indexer relay",
                                                    class: "p-1.5 rounded-lg text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer",
                                                    onclick: move |_| remove_indexer_relay(index),
                                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                                }
                                            }
                                        }
                                        RelayStatusLine { stats }
                                    }
                                }
                            }
                        }
                    }
                    RelayUrlInput {
                        text: new_indexer_relay,
                        error: indexer_error,
                        existing: indexer_relays.read().clone(),
                        placeholder: "wss://purplepag.es",
                        on_add: move |url: String| {
                            indexer_relays.write().push(url.clone());
                            relay::nip11_info::ensure_nip11_for(vec![url]);
                        },
                    }
                }

                SettingsSectionCard {
                    title: "Favorite / Feed Relays".to_string(),
                    description: Some(section_hint(RelaySectionKind::FavoriteFeed).to_string()),
                    protocol_tag: Some("kind 10012".to_string()),
                    icon: Some(rsx! { GlobeIcon { class: "w-5 h-5".to_string() } }),
                    tone: SettingsTone::Emerald,
                    header_action: Some(rsx! {
                        button {
                            r#type: "button",
                            class: "text-xs font-medium text-blue-600 dark:text-blue-400 hover:underline cursor-pointer",
                            onclick: move |_| favorite_relays.set(relay::default_favorite_relays()),
                            "Reset defaults"
                        }
                    }),

                    SectionExplainer { kind: RelaySectionKind::FavoriteFeed }
                    div { class: "space-y-2",
                        for (index, url) in favorite_relays.read().iter().enumerate() {
                            {
                                let url_clone = url.clone();
                                let stats = lookup_stats(&url_clone);
                                rsx! {
                                    div {
                                        key: "{url_clone}",
                                        class: "p-3 rounded-xl bg-muted/35 border border-border/60 space-y-1.5",
                                        div { class: "flex items-center justify-between gap-2",
                                            div { class: "flex items-center gap-2 min-w-0 flex-1",
                                                GlobeIcon { class: "w-4 h-4 text-emerald-500 shrink-0".to_string() }
                                                if can_open_relay_detail(&url_clone) {
                                                    Link {
                                                        to: relay_detail_route(&url_clone),
                                                        class: "text-sm text-foreground hover:underline break-all min-w-0",
                                                        RelayDisplayName { url: url_clone.clone() }
                                                    }
                                                } else {
                                                    RelayDisplayName { url: url_clone.clone() }
                                                }
                                            }
                                            div { class: "flex items-center gap-1.5 shrink-0",
                                                RunCheckupButton { url: url_clone.clone(), checkup_relay_url }
                                                button {
                                                    r#type: "button",
                                                    aria_label: "Remove favorite relay",
                                                    class: "p-1.5 rounded-lg text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer",
                                                    onclick: move |_| remove_favorite_relay(index),
                                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                                }
                                            }
                                        }
                                        RelayStatusLine { stats }
                                    }
                                }
                            }
                        }
                    }
                    RelayUrlInput {
                        text: new_favorite_relay,
                        error: favorite_error,
                        existing: favorite_relays.read().clone(),
                        placeholder: "wss://nostr.wine",
                        on_add: move |url: String| {
                            favorite_relays.write().push(url.clone());
                            relay::nip11_info::ensure_nip11_for(vec![url]);
                        },
                    }
                }
            }

            // ── TAB 3: Private & Outbox (Outbox 10013, Proxy 10087, Trusted 10089, Broadcast 10088) ──
            if cur_tab == RelayTab::Private && auth.is_authenticated {
                SettingsSectionCard {
                    title: "Private Outbox Relays".to_string(),
                    description: Some(section_hint(RelaySectionKind::PrivateOutbox).to_string()),
                    protocol_tag: Some("kind 10013 · Private".to_string()),
                    icon: Some(rsx! { LockIcon { class: "w-5 h-5".to_string() } }),
                    tone: SettingsTone::Violet,
                    header_action: Some(rsx! {
                        button {
                            r#type: "button",
                            class: "text-xs font-medium text-blue-600 dark:text-blue-400 hover:underline cursor-pointer",
                            onclick: move |_| outbox_relays.write().clear(),
                            "Clear all"
                        }
                    }),

                    SectionExplainer { kind: RelaySectionKind::PrivateOutbox }
                    div { class: "space-y-2",
                        if outbox_relays.read().is_empty() {
                            p { class: "text-center py-4 text-xs text-muted-foreground", "No private outbox relays configured" }
                        }
                        for (index, url) in outbox_relays.read().iter().enumerate() {
                            {
                                let url_clone = url.clone();
                                rsx! {
                                    div {
                                        key: "{url_clone}",
                                        class: "p-3 rounded-xl bg-muted/35 border border-border/60 flex items-center justify-between gap-2",
                                        div { class: "flex items-center gap-2 min-w-0 flex-1",
                                            LockIcon { class: "w-4 h-4 text-violet-500 shrink-0".to_string() }
                                            RelayDisplayName { url: url_clone.clone() }
                                        }
                                        div { class: "flex items-center gap-1.5 shrink-0",
                                            RunCheckupButton { url: url_clone, checkup_relay_url }
                                            button {
                                                r#type: "button",
                                                aria_label: "Remove outbox relay",
                                                class: "p-1.5 rounded-lg text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer",
                                                onclick: move |_| remove_outbox_relay(index),
                                                XIcon { class: "w-3.5 h-3.5".to_string() }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    RelayUrlInput {
                        text: new_outbox_relay,
                        error: outbox_error,
                        existing: outbox_relays.read().clone(),
                        placeholder: "wss://relay.example.com",
                        on_add: move |url: String| {
                            outbox_relays.write().push(url.clone());
                            relay::nip11_info::ensure_nip11_for(vec![url]);
                        },
                    }
                }

                SettingsSectionCard {
                    title: "Proxy Relays".to_string(),
                    description: Some(section_hint(RelaySectionKind::Proxy).to_string()),
                    protocol_tag: Some("kind 10087 · Private".to_string()),
                    icon: Some(rsx! { ShieldIcon { class: "w-5 h-5".to_string() } }),
                    tone: SettingsTone::Amber,
                    header_action: Some(rsx! {
                        button {
                            r#type: "button",
                            class: "text-xs font-medium text-blue-600 dark:text-blue-400 hover:underline cursor-pointer",
                            onclick: move |_| proxy_relays.write().clear(),
                            "Clear all"
                        }
                    }),

                    SectionExplainer { kind: RelaySectionKind::Proxy }
                    div { class: "space-y-2",
                        if proxy_relays.read().is_empty() {
                            p { class: "text-center py-4 text-xs text-muted-foreground", "No proxy relays configured" }
                        }
                        for (index, url) in proxy_relays.read().iter().enumerate() {
                            {
                                let url_clone = url.clone();
                                rsx! {
                                    div {
                                        key: "{url_clone}",
                                        class: "p-3 rounded-xl bg-muted/35 border border-border/60 flex items-center justify-between gap-2",
                                        div { class: "flex items-center gap-2 min-w-0 flex-1",
                                            ShieldIcon { class: "w-4 h-4 text-amber-500 shrink-0".to_string() }
                                            RelayDisplayName { url: url_clone.clone() }
                                        }
                                        div { class: "flex items-center gap-1.5 shrink-0",
                                            RunCheckupButton { url: url_clone, checkup_relay_url }
                                            button {
                                                r#type: "button",
                                                aria_label: "Remove proxy relay",
                                                class: "p-1.5 rounded-lg text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer",
                                                onclick: move |_| remove_proxy_relay(index),
                                                XIcon { class: "w-3.5 h-3.5".to_string() }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    RelayUrlInput {
                        text: new_proxy_relay,
                        error: proxy_error,
                        existing: proxy_relays.read().clone(),
                        placeholder: "wss://relay.example.com",
                        on_add: move |url: String| {
                            proxy_relays.write().push(url.clone());
                            relay::nip11_info::ensure_nip11_for(vec![url]);
                        },
                    }
                }

                SettingsSectionCard {
                    title: "Trusted Relays".to_string(),
                    description: Some(section_hint(RelaySectionKind::Trusted).to_string()),
                    protocol_tag: Some("kind 10089 · Private".to_string()),
                    icon: Some(rsx! { ShieldIcon { class: "w-5 h-5".to_string() } }),
                    tone: SettingsTone::Emerald,
                    header_action: Some(rsx! {
                        button {
                            r#type: "button",
                            class: "text-xs font-medium text-blue-600 dark:text-blue-400 hover:underline cursor-pointer",
                            onclick: move |_| trusted_relays.write().clear(),
                            "Clear all"
                        }
                    }),

                    SectionExplainer { kind: RelaySectionKind::Trusted }
                    div { class: "space-y-2",
                        if trusted_relays.read().is_empty() {
                            p { class: "text-center py-4 text-xs text-muted-foreground", "No trusted relays configured" }
                        }
                        for (index, url) in trusted_relays.read().iter().enumerate() {
                            {
                                let url_clone = url.clone();
                                rsx! {
                                    div {
                                        key: "{url_clone}",
                                        class: "p-3 rounded-xl bg-muted/35 border border-border/60 flex items-center justify-between gap-2",
                                        div { class: "flex items-center gap-2 min-w-0 flex-1",
                                            LockIcon { class: "w-4 h-4 text-emerald-500 shrink-0".to_string() }
                                            RelayDisplayName { url: url_clone.clone() }
                                        }
                                        div { class: "flex items-center gap-1.5 shrink-0",
                                            RunCheckupButton { url: url_clone, checkup_relay_url }
                                            button {
                                                r#type: "button",
                                                aria_label: "Remove trusted relay",
                                                class: "p-1.5 rounded-lg text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer",
                                                onclick: move |_| remove_trusted_relay(index),
                                                XIcon { class: "w-3.5 h-3.5".to_string() }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    RelayUrlInput {
                        text: new_trusted_relay,
                        error: trusted_error,
                        existing: trusted_relays.read().clone(),
                        placeholder: "wss://relay.example.com",
                        on_add: move |url: String| {
                            trusted_relays.write().push(url.clone());
                            relay::nip11_info::ensure_nip11_for(vec![url]);
                        },
                    }
                }

                SettingsSectionCard {
                    title: "Broadcast Relays".to_string(),
                    description: Some(section_hint(RelaySectionKind::Broadcast).to_string()),
                    protocol_tag: Some("kind 10088 + local".to_string()),
                    icon: Some(rsx! { RadioIcon { class: "w-5 h-5".to_string() } }),
                    tone: SettingsTone::Primary,
                    header_action: Some(rsx! {
                        button {
                            r#type: "button",
                            class: "text-xs font-medium text-blue-600 dark:text-blue-400 hover:underline cursor-pointer",
                            onclick: move |_| {
                                match relay::save_broadcast_relays(&Vec::new()) {
                                    Ok(()) => {
                                        broadcast_relays.set(Vec::new());
                                        *relay::BROADCAST_RELAYS.write() = Vec::new();
                                        baseline.with_mut(|b| b.broadcast.clear());
                                        broadcast_error.set(None);
                                    }
                                    Err(e) => broadcast_error.set(Some(e)),
                                }
                            },
                            "Clear all"
                        }
                    }),

                    SectionExplainer { kind: RelaySectionKind::Broadcast }
                    div { class: "space-y-2",
                        if broadcast_relays.read().is_empty() {
                            p { class: "text-center py-4 text-xs text-muted-foreground", "No broadcast relays configured" }
                        }
                        for (index, url) in broadcast_relays.read().iter().enumerate() {
                            {
                                let url_clone = url.clone();
                                let stats = lookup_stats(&url_clone);
                                rsx! {
                                    div {
                                        key: "{url_clone}",
                                        class: "p-3 rounded-xl bg-muted/35 border border-border/60 space-y-1.5",
                                        div { class: "flex items-center justify-between gap-2",
                                            div { class: "flex items-center gap-2 min-w-0 flex-1",
                                                RadioIcon { class: "w-4 h-4 text-blue-500 shrink-0".to_string() }
                                                if can_open_relay_detail(&url_clone) {
                                                    Link {
                                                        to: relay_detail_route(&url_clone),
                                                        class: "text-sm text-foreground hover:underline break-all min-w-0",
                                                        RelayDisplayName { url: url_clone.clone() }
                                                    }
                                                } else {
                                                    RelayDisplayName { url: url_clone.clone() }
                                                }
                                            }
                                            div { class: "flex items-center gap-1.5 shrink-0",
                                                RunCheckupButton { url: url_clone.clone(), checkup_relay_url }
                                                button {
                                                    r#type: "button",
                                                    aria_label: "Remove broadcast relay",
                                                    class: "p-1.5 rounded-lg text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer",
                                                    onclick: move |_| remove_broadcast_relay(index),
                                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                                }
                                            }
                                        }
                                        RelayStatusLine { stats }
                                    }
                                }
                            }
                        }
                    }
                    RelayUrlInput {
                        text: new_broadcast_relay,
                        error: broadcast_error,
                        existing: broadcast_relays.read().clone(),
                        placeholder: "wss://relay.example.com",
                        allow_insecure: true,
                        on_add: move |url: String| {
                            let mut relays = broadcast_relays.read().clone();
                            relays.push(url.clone());
                            match relay::save_broadcast_relays(&relays) {
                                Ok(()) => {
                                    broadcast_relays.set(relays.clone());
                                    *relay::BROADCAST_RELAYS.write() = relays.clone();
                                    baseline.with_mut(|b| b.broadcast = relays);
                                    broadcast_error.set(None);
                                }
                                Err(e) => broadcast_error.set(Some(e)),
                            }
                            relay::nip11_info::ensure_nip11_for(vec![url]);
                        },
                    }
                }
            }

            // ── TAB 4: Blocked & Local (Blocked 10006, Local device-only) ──
            if cur_tab == RelayTab::BlockedLocal && auth.is_authenticated {
                SettingsSectionCard {
                    title: "Blocked Relays".to_string(),
                    description: Some(section_hint(RelaySectionKind::Blocked).to_string()),
                    protocol_tag: Some("NIP-51 · kind 10006".to_string()),
                    icon: Some(rsx! { XCircleIcon { class: "w-5 h-5".to_string() } }),
                    tone: SettingsTone::Destructive,
                    header_action: Some(rsx! {
                        button {
                            r#type: "button",
                            class: "text-xs font-medium text-blue-600 dark:text-blue-400 hover:underline cursor-pointer",
                            onclick: move |_| blocked_relays.write().clear(),
                            "Clear all"
                        }
                    }),

                    SectionExplainer { kind: RelaySectionKind::Blocked }
                    div { class: "space-y-2",
                        if blocked_relays.read().is_empty() {
                            p { class: "text-center py-4 text-xs text-muted-foreground", "No blocked relays" }
                        }
                        for (index, url) in blocked_relays.read().iter().enumerate() {
                            {
                                let url_clone = url.clone();
                                rsx! {
                                    div {
                                        key: "{url_clone}",
                                        class: "p-3 rounded-xl bg-muted/35 border border-border/60 flex items-center justify-between gap-2",
                                        div { class: "flex items-center gap-2 min-w-0 flex-1",
                                            XCircleIcon { class: "w-4 h-4 text-destructive shrink-0".to_string() }
                                            RelayDisplayName { url: url_clone }
                                        }
                                        button {
                                            r#type: "button",
                                            aria_label: "Remove blocked relay",
                                            class: "p-1.5 rounded-lg text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer",
                                            onclick: move |_| remove_blocked_relay(index),
                                            XIcon { class: "w-3.5 h-3.5".to_string() }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    RelayUrlInput {
                        text: new_blocked_relay,
                        error: blocked_error,
                        existing: blocked_relays.read().clone(),
                        placeholder: "wss://spam-relay.example.com",
                        on_add: move |url: String| {
                            blocked_relays.write().push(url.clone());
                            relay::nip11_info::ensure_nip11_for(vec![url]);
                        },
                    }
                }

                SettingsSectionCard {
                    title: "Local Relays".to_string(),
                    description: Some(section_hint(RelaySectionKind::Local).to_string()),
                    protocol_tag: Some("On-device only".to_string()),
                    icon: Some(rsx! { GlobeIcon { class: "w-5 h-5".to_string() } }),
                    tone: SettingsTone::Violet,
                    header_action: Some(rsx! {
                        button {
                            r#type: "button",
                            class: "text-xs font-medium text-blue-600 dark:text-blue-400 hover:underline cursor-pointer",
                            onclick: move |_| {
                                relay::save_local_relays(&Vec::new());
                                local_relays.set(Vec::new());
                                *relay::LOCAL_RELAYS.write() = Vec::new();
                                baseline.with_mut(|b| b.local.clear());
                            },
                            "Clear all"
                        }
                    }),

                    SectionExplainer { kind: RelaySectionKind::Local }
                    div { class: "space-y-2",
                        if local_relays.read().is_empty() {
                            p { class: "text-center py-4 text-xs text-muted-foreground", "No local relays configured" }
                        }
                        for (index, url) in local_relays.read().iter().enumerate() {
                            {
                                let url_clone = url.clone();
                                let stats = lookup_stats(&url_clone);
                                rsx! {
                                    div {
                                        key: "{url_clone}",
                                        class: "p-3 rounded-xl bg-muted/35 border border-border/60 space-y-1.5",
                                        div { class: "flex items-center justify-between gap-2",
                                            div { class: "flex items-center gap-2 min-w-0 flex-1",
                                                GlobeIcon { class: "w-4 h-4 text-violet-500 shrink-0".to_string() }
                                                if can_open_relay_detail(&url_clone) {
                                                    Link {
                                                        to: relay_detail_route(&url_clone),
                                                        class: "text-sm text-foreground hover:underline break-all min-w-0",
                                                        RelayDisplayName { url: url_clone.clone() }
                                                    }
                                                } else {
                                                    RelayDisplayName { url: url_clone.clone() }
                                                }
                                            }
                                            div { class: "flex items-center gap-1.5 shrink-0",
                                                RunCheckupButton { url: url_clone.clone(), checkup_relay_url }
                                                button {
                                                    r#type: "button",
                                                    aria_label: "Remove local relay",
                                                    class: "p-1.5 rounded-lg text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer",
                                                    onclick: move |_| remove_local_relay(index),
                                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                                }
                                            }
                                        }
                                        RelayStatusLine { stats }
                                    }
                                }
                            }
                        }
                    }
                    RelayUrlInput {
                        text: new_local_relay,
                        error: local_error,
                        existing: local_relays.read().clone(),
                        placeholder: "ws://localhost:7777 or ws://192.168.1.100:4869",
                        allow_insecure: true,
                        on_add: move |url: String| {
                            let mut relays = local_relays.read().clone();
                            relays.push(url.clone());
                            relay::save_local_relays(&relays);
                            local_relays.set(relays.clone());
                            *relay::LOCAL_RELAYS.write() = relays.clone();
                            baseline.with_mut(|b| b.local = relays);
                            relay::nip11_info::ensure_nip11_for(vec![url]);
                        },
                    }
                }
            }

            // ── TAB 5: NIP-42 Relay Authentication Decisions (NEW) ──
            if cur_tab == RelayTab::Auth {
                SettingsSectionCard {
                    title: "NIP-42 Relay Authentication Rules".to_string(),
                    description: Some("Manage saved per-relay authentication permissions created when relays request a NIP-42 signed AUTH challenge. Revoking a rule returns that relay to prompt-on-demand.".to_string()),
                    protocol_tag: Some("NIP-42 · Kind 22242".to_string()),
                    icon: Some(rsx! { ShieldIcon { class: "w-5 h-5".to_string() } }),
                    tone: SettingsTone::Primary,
                    header_action: (!persisted_auth.is_empty()).then(|| rsx! {
                        button {
                            r#type: "button",
                            class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-destructive/30 bg-destructive/10 hover:bg-destructive/15 text-destructive text-xs font-semibold transition cursor-pointer",
                            onclick: move |_| {
                                auth_coordinator::clear_all_persisted_decisions();
                                let next = *auth_decisions_tick.peek() + 1;
                                auth_decisions_tick.set(next);
                            },
                            TrashIcon { class: "w-3.5 h-3.5".to_string() }
                            "Clear All"
                        }
                    }),

                    if persisted_auth.is_empty() {
                        div { class: "py-10 text-center space-y-2",
                            div { class: "w-11 h-11 mx-auto rounded-2xl bg-muted flex items-center justify-center text-muted-foreground",
                                ShieldIcon { class: "w-5 h-5".to_string() }
                            }
                            h3 { class: "text-sm font-semibold text-foreground", "No saved NIP-42 rules" }
                            p { class: "text-xs text-muted-foreground max-w-sm mx-auto",
                                "When a relay requests NIP-42 authentication and you choose \"Always allow\" or \"Always deny\", your decision will appear here for easy review or revocation."
                            }
                        }
                    } else {
                        div { class: "divide-y divide-border/60 rounded-xl border border-border/60 overflow-hidden",
                            for (relay_key, decision) in persisted_auth {
                                {
                                    let is_always = decision == PersistedAuthDecision::Always;
                                    let rk_toggle = relay_key.clone();
                                    let rk_revoke = relay_key.clone();
                                    rsx! {
                                        div {
                                            key: "auth-{relay_key}",
                                            class: "p-3.5 bg-background flex items-center justify-between gap-3 flex-wrap",
                                            div { class: "min-w-0 flex-1 space-y-0.5",
                                                div { class: "text-sm font-medium text-foreground break-all",
                                                    RelayDisplayName { url: relay_key.clone() }
                                                }
                                                div { class: "text-[11px] font-mono text-muted-foreground truncate",
                                                    "{relay_key}"
                                                }
                                            }
                                            div { class: "flex items-center gap-2 shrink-0",
                                                SettingsStatusPill {
                                                    label: if is_always { "Always allow".to_string() } else { "Always deny".to_string() },
                                                    tone: if is_always { SettingsTone::Emerald } else { SettingsTone::Destructive },
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                                                    onclick: move |_| {
                                                        let flipped = if is_always {
                                                            PersistedAuthDecision::Never
                                                        } else {
                                                            PersistedAuthDecision::Always
                                                        };
                                                        auth_coordinator::set_persisted_decision(&rk_toggle, flipped);
                                                        let next = *auth_decisions_tick.peek() + 1;
                                                        auth_decisions_tick.set(next);
                                                    },
                                                    if is_always { "Switch to Deny" } else { "Switch to Allow" }
                                                }
                                                button {
                                                    r#type: "button",
                                                    title: "Revoke rule (ask next time)",
                                                    class: "p-1.5 rounded-lg text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer",
                                                    onclick: move |_| {
                                                        auth_coordinator::clear_persisted_decision(&rk_revoke);
                                                        let next = *auth_decisions_tick.peek() + 1;
                                                        auth_decisions_tick.set(next);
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
                }
            }

            // ── TAB 6: Live Pool (Read-only live connections & telemetry) ──
            if cur_tab == RelayTab::LivePool {
                SettingsSectionCard {
                    title: "Live Relay Pool".to_string(),
                    description: Some(section_hint(RelaySectionKind::Connected).to_string()),
                    protocol_tag: Some("Read-only".to_string()),
                    icon: Some(rsx! { RadioIcon { class: "w-5 h-5".to_string() } }),
                    tone: SettingsTone::Emerald,
                    header_action: Some(rsx! {
                        div { class: "flex items-center gap-2",
                            SettingsStatusPill {
                                label: format!("{connected_count} connected"),
                                tone: if connected_count > 0 { SettingsTone::Emerald } else { SettingsTone::Neutral },
                            }
                            button {
                                r#type: "button",
                                title: "Refresh live relay pool status",
                                class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                                onclick: move |_| {
                                    let next_tick = *pool_refresh_tick.peek() + 1;
                                    pool_refresh_tick.set(next_tick);
                                },
                                RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                                "Refresh"
                            }
                        }
                    }),

                    SectionExplainer { kind: RelaySectionKind::Connected }
                    match &*connection_info.read() {
                        Some(relays) if !relays.is_empty() => rsx! {
                            div { class: "space-y-2",
                                for relay_info in relays.iter() {
                                    div {
                                        key: "{relay_info.url}",
                                        class: "p-3 rounded-xl bg-muted/35 border border-border/60 space-y-1.5",
                                        div { class: "flex items-center justify-between gap-2",
                                            div { class: "flex items-center gap-2.5 min-w-0 flex-1",
                                                span { class: "{status_dot_class(relay_info.status_str())}" }
                                                if can_open_relay_detail(&relay_info.url) {
                                                    Link {
                                                        to: relay_detail_route(&relay_info.url),
                                                        class: "text-sm text-foreground hover:underline break-all min-w-0",
                                                        RelayDisplayName { url: relay_info.url.clone() }
                                                    }
                                                } else {
                                                    RelayDisplayName { url: relay_info.url.clone() }
                                                }
                                            }
                                            div { class: "flex items-center gap-1.5 text-[11px] font-semibold shrink-0",
                                                if relay_info.has_read {
                                                    span { class: "px-1.5 py-0.5 rounded-md bg-emerald-500/12 text-emerald-700 dark:text-emerald-300", "R" }
                                                }
                                                if relay_info.has_write {
                                                    span { class: "px-1.5 py-0.5 rounded-md bg-blue-500/12 text-blue-700 dark:text-blue-300", "W" }
                                                }
                                                if relay_info.is_gossip {
                                                    span { class: "px-1.5 py-0.5 rounded-md bg-violet-500/12 text-violet-700 dark:text-violet-300", "G" }
                                                }
                                                RunCheckupButton {
                                                    url: relay_info.url.clone(),
                                                    checkup_relay_url,
                                                }
                                            }
                                        }
                                        div { class: "flex items-center gap-3 text-[11px] text-muted-foreground tabular-nums flex-wrap",
                                            span { class: "{status_text_class(relay_info.status_str())}", "{relay_info.status_str()}" }
                                            span { "In {format_bytes(relay_info.bytes_received)}" }
                                            span { "Out {format_bytes(relay_info.bytes_sent)}" }
                                            if relay_info.connection_attempts > 0 {
                                                span { "{relay_info.success_rate as u8}% success" }
                                            }
                                        }
                                    }
                                }
                            }
                        },
                        Some(_) => rsx! {
                            div { class: "py-8 text-center text-xs text-muted-foreground", "No relays currently connected" }
                        },
                        None => rsx! {
                            div { class: "py-8 text-center text-xs text-muted-foreground", "Loading relay pool..." }
                        },
                    }
                }
            }

            // Sticky Bottom Unsaved-Changes & Publish Status Bar
            if auth.is_authenticated && (is_dirty || save_status.read().is_some()) {
                div { class: "sticky bottom-4 z-10 rounded-2xl border border-border bg-card/95 backdrop-blur-md shadow-lg px-4 py-3 flex items-center justify-between gap-3 flex-wrap",
                    div { class: "flex items-center gap-2 text-xs min-w-0",
                        if let Some((ok, ref msg)) = *save_status.read() {
                            if ok {
                                CheckCircleIcon { class: "w-4 h-4 text-emerald-500 shrink-0".to_string() }
                                span { class: "font-medium text-emerald-700 dark:text-emerald-300", "{msg}" }
                            } else {
                                AlertTriangleIcon { class: "w-4 h-4 text-destructive shrink-0".to_string() }
                                span { class: "font-medium text-destructive", "{msg}" }
                            }
                        } else {
                            AlertTriangleIcon { class: "w-4 h-4 text-amber-500 shrink-0".to_string() }
                            span { class: "font-medium text-foreground",
                                "You have unpublished relay list edits"
                            }
                        }
                    }
                    if is_dirty {
                        div { class: "flex items-center gap-2 shrink-0",
                            button {
                                r#type: "button",
                                disabled: *publishing.read(),
                                class: "px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer disabled:opacity-50",
                                onclick: discard_changes,
                                "Discard"
                            }
                            button {
                                r#type: "button",
                                disabled: *publishing.read(),
                                class: "px-3.5 py-1.5 rounded-xl bg-blue-500 hover:bg-blue-600 text-white text-xs font-semibold transition cursor-pointer disabled:opacity-50",
                                onclick: publish_relay_lists,
                                if *publishing.read() { "Publishing..." } else { "Publish Relay Lists" }
                            }
                        }
                    }
                }
            }

            if let Some(target_url) = checkup_relay_url.read().clone() {
                Modal {
                    open: true,
                    title: Some("Relay Health Checkup".to_string()),
                    size: Some(ModalSize::Xl),
                    anchor: ModalAnchor::Top,
                    class: Some("rounded-2xl".to_string()),
                    on_close: move |_| checkup_relay_url.set(None),
                    ModalBody {
                        div { class: "space-y-3",
                            div { class: "flex items-center justify-between gap-2 flex-wrap text-xs text-muted-foreground",
                                span { class: "font-mono break-all text-foreground", "{target_url}" }
                                if can_open_relay_detail(&target_url) {
                                    Link {
                                        to: relay_detail_route(&target_url),
                                        class: "text-blue-600 dark:text-blue-400 hover:underline font-medium shrink-0",
                                        onclick: move |_| checkup_relay_url.set(None),
                                        "Open full relay page →"
                                    }
                                }
                            }
                            RelayCheckupPanel {
                                relay_url: target_url.clone(),
                                auto_run: true,
                            }
                        }
                    }
                    ModalFooter {
                        button {
                            r#type: "button",
                            class: "px-3.5 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                            onclick: move |_| checkup_relay_url.set(None),
                            "Close"
                        }
                    }
                }
            }

            DevToolsDrawer { open: devtools_open }
        }
    }
}
