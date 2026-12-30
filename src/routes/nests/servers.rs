use crate::components::composer::{ComposerCard, ComposerField};
use crate::components::icons::{
    ArrowLeftIcon, CheckCircleIcon, ChevronDownIcon, ChevronUpIcon, PlusIcon, RadioIcon,
    RefreshIcon, TrashIcon, XCircleIcon,
};
use crate::hooks::{calculate_multi_hash, use_stale_guard, use_unsaved_changes};
use crate::routes::Route;
use crate::stores::auth_store;
use crate::stores::nostr_client::{self, CLIENT_INITIALIZED, HAS_SIGNER};
use crate::stores::ui::notices::{self, NoticeLevel, UserNotice};
use crate::utils::nips::nip53::{derive_auth_url, parse_nests_servers, NestsServer};
use dioxus::prelude::Event as DioxusEvent;
use dioxus::prelude::*;
use nostr_sdk::prelude::*;
use std::collections::HashMap;

const DEFAULT_MOQ_RELAY: &str = "https://moq.nostrnests.com:4443";
const DEFAULT_MOQ_AUTH: &str = "https://moq-auth.nostrnests.com";

#[derive(Clone, Copy, PartialEq, Eq)]
enum HealthStatus {
    Checking,
    Online,
    Offline,
}

#[component]
pub fn NestServers() -> Element {
    let navigator = use_navigator();
    let is_logged_in = use_memo(move || *HAS_SIGNER.read());
    let mut servers = use_signal(Vec::<NestsServer>::new);
    let mut loading = use_signal(|| true);
    let mut relay_url = use_signal(String::new);
    let mut auth_url = use_signal(String::new);
    let mut auth_manually_edited = use_signal(|| false);
    let mut is_saving = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut health_map = use_signal(HashMap::<String, HealthStatus>::new);
    let fetch_guard = use_stale_guard();

    let content_hash = use_memo(move || {
        let joined: String = servers
            .read()
            .iter()
            .map(|s| format!("{}|{}", s.relay_url, s.auth_url))
            .collect::<Vec<_>>()
            .join("\n");
        calculate_multi_hash(&[&joined])
    });
    let unsaved = use_unsaved_changes(content_hash);

    use_effect(move || {
        let client_ready = *CLIENT_INITIALIZED.read();
        let has_signer = *HAS_SIGNER.read();
        let relays_applied = *crate::stores::relay::USER_RELAYS_APPLIED.read();
        if !client_ready || !has_signer || !relays_applied {
            return;
        }
        let stamp = fetch_guard.bump();
        spawn(async move {
            loading.set(true);
            if let Some(pk) = auth_store::get_pubkey()
                && let Ok(author) = PublicKey::from_hex(&pk)
            {
                let filter = nostr::filter::Filter::new()
                    .kind(Kind::Custom(10112))
                    .author(author)
                    .limit(5);
                match nostr_client::fetch_events_aggregated(
                    filter,
                    std::time::Duration::from_secs(10),
                )
                .await
                {
                    Ok(events) => {
                        if fetch_guard.is_stale(stamp) {
                            return;
                        }
                        if let Some(event) = events.iter().max_by_key(|e| e.created_at) {
                            let parsed = parse_nests_servers(event);
                            if !parsed.is_empty() {
                                servers.set(parsed);
                            }
                        }
                        unsaved.mark_saved(*content_hash.peek());
                    }
                    Err(e) => {
                        log::error!("Failed to fetch nest servers: {}", e);
                    }
                }
            }
            if !fetch_guard.is_stale(stamp) {
                loading.set(false);
            }
        });
    });

    if !is_logged_in() {
        return rsx! {
            div { class: "min-h-dynamic-screen flex flex-col bg-background",
                div { class: "sticky top-0 z-30 bg-background/90 backdrop-blur-md border-b border-border pt-safe-top",
                    div { class: "h-[52px] px-3 sm:px-4 flex items-center gap-3",
                        Link {
                            to: Route::NestsHome {},
                            class: "p-2 hover:bg-accent rounded-xl transition",
                            ArrowLeftIcon { class: "w-5 h-5".to_string() }
                        }
                        h1 { class: "text-base font-bold", "Audio Servers" }
                    }
                }
                div { class: "flex-1 flex items-center justify-center p-6",
                    div { class: "max-w-sm w-full rounded-2xl bg-card border border-border p-6 text-center space-y-4",
                        div { class: "w-14 h-14 mx-auto rounded-2xl nb-orb-surface flex items-center justify-center text-primary",
                            RadioIcon { class: "w-7 h-7".to_string() }
                        }
                        h2 { class: "text-lg font-bold", "Sign In Required" }
                        p { class: "text-sm text-muted-foreground",
                            "Sign in with your Nostr account to manage your NIP-53 Nest MoQ audio servers (Kind 10112)."
                        }
                        Link {
                            to: Route::NestsHome {},
                            class: "inline-flex items-center justify-center px-5 py-2.5 bg-primary text-primary-foreground rounded-full text-sm font-semibold hover:bg-primary/90 transition",
                            "Back to Nests"
                        }
                    }
                }
            }
        };
    }

    let mut handle_probe_health = move |auth: String| {
        let trimmed = auth.trim().trim_end_matches('/');
        let probe_url = format!("{}/health", trimmed);
        let key = auth.clone();
        if !nostrblue_protocol::validation::is_public_media_url(trimmed)
            || !nostrblue_protocol::validation::is_public_media_url(&probe_url)
        {
            health_map.write().insert(key, HealthStatus::Offline);
            error.set(Some(
                "Blocked health check: auth URL must be a public https:// endpoint".to_string(),
            ));
            return;
        }
        health_map.write().insert(key.clone(), HealthStatus::Checking);
        spawn(async move {
            let status = match crate::platform::http::http_client() {
                Ok(client) => match client.get(&probe_url).send().await {
                    Ok(resp) if resp.status().is_success() || resp.status().as_u16() == 404 => {
                        HealthStatus::Online
                    }
                    _ => HealthStatus::Offline,
                },
                Err(_) => HealthStatus::Offline,
            };
            health_map.write().insert(key, status);
        });
    };

    let handle_add_default = move |_: DioxusEvent<MouseData>| {
        let mut current = servers.write();
        if current
            .iter()
            .any(|s| s.relay_url.eq_ignore_ascii_case(DEFAULT_MOQ_RELAY))
        {
            error.set(Some("Default public server is already in your list".to_string()));
            return;
        }
        current.push(NestsServer {
            relay_url: DEFAULT_MOQ_RELAY.to_string(),
            auth_url: DEFAULT_MOQ_AUTH.to_string(),
        });
        error.set(None);
    };

    let handle_add = move |_: DioxusEvent<MouseData>| {
        let relay_val = relay_url.read().trim().trim_end_matches('/').to_string();
        let auth_val = auth_url.read().trim().trim_end_matches('/').to_string();
        if relay_val.is_empty() || auth_val.is_empty() {
            error.set(Some("Both MoQ relay URL and auth URL are required".to_string()));
            return;
        }
        if !nostrblue_protocol::validation::is_public_media_url(&relay_val) {
            error.set(Some(
                "MoQ relay URL must be a public https:// endpoint (e.g., https://moq.nostrnests.com:4443)".to_string(),
            ));
            return;
        }
        if !nostrblue_protocol::validation::is_public_media_url(&auth_val) {
            error.set(Some(
                "Auth URL must be a public https:// endpoint (e.g., https://moq-auth.nostrnests.com)".to_string(),
            ));
            return;
        }
        {
            let mut current = servers.write();
            if current
                .iter()
                .any(|s| s.relay_url.eq_ignore_ascii_case(&relay_val))
            {
                error.set(Some("This relay URL is already in your server list".to_string()));
                return;
            }
            current.push(NestsServer {
                relay_url: relay_val,
                auth_url: auth_val,
            });
        }
        relay_url.set(String::new());
        auth_url.set(String::new());
        auth_manually_edited.set(false);
        error.set(None);
    };

    let handle_save = move |_: DioxusEvent<MouseData>| {
        if *is_saving.read() {
            return;
        }
        let servers_val = servers.read().clone();
        if servers_val.iter().any(|s| {
            !nostrblue_protocol::validation::is_public_media_url(&s.relay_url)
                || !nostrblue_protocol::validation::is_public_media_url(&s.auth_url)
        }) {
            error.set(Some(
                "All saved Nests relay and auth URLs must be public https:// endpoints."
                    .to_string(),
            ));
            return;
        }
        is_saving.set(true);
        error.set(None);
        spawn(async move {
            let tags = crate::utils::nips::nip53::build_nests_servers_tags(&servers_val);
            let builder = EventBuilder::new(Kind::Custom(10112), "").tags(tags);
            match crate::stores::publish_queue::enqueue_builder(
                builder,
                crate::stores::publish_queue::types::QueueEventType::Other(
                    "nest-servers".to_string(),
                ),
            )
            .await
            {
                Ok(_) => {
                    unsaved.mark_saved(*content_hash.peek());
                    notices::push_notice(UserNotice::General {
                        level: NoticeLevel::Success,
                        title: "Audio servers saved".to_string(),
                        body: "Published your Kind 10112 Nests server list.".to_string(),
                    });
                    is_saving.set(false);
                    navigator.push(Route::NestsHome {});
                }
                Err(e) => {
                    error.set(Some(format!("Failed to save: {}", e)));
                    is_saving.set(false);
                }
            }
        });
    };

    let server_count = servers.read().len();

    rsx! {
        div { class: "min-h-dynamic-screen pb-mobile-shell sm:pb-safe-player bg-background",
            // Single 52px frosted custom header
            div { class: "sticky top-0 z-30 bg-background/90 backdrop-blur-md border-b border-border pt-safe-top",
                div { class: "h-[52px] px-3 sm:px-4 max-w-2xl mx-auto flex items-center justify-between gap-3",
                    div { class: "flex items-center gap-2 min-w-0",
                        Link {
                            to: Route::NestsHome {},
                            aria_label: "Back to Nests",
                            class: "p-2 hover:bg-accent rounded-xl transition shrink-0",
                            ArrowLeftIcon { class: "w-5 h-5".to_string() }
                        }
                        div { class: "min-w-0",
                            h1 { class: "text-base font-bold truncate", "Nest Audio Servers" }
                        }
                    }
                    if *unsaved.is_dirty.read() {
                        span { class: "px-2 py-0.5 rounded-full text-[11px] font-medium bg-amber-500/15 text-amber-600 dark:text-amber-400 shrink-0",
                            "Unsaved"
                        }
                    }
                }
            }

            div { class: "p-4 max-w-2xl mx-auto space-y-5",
                if *loading.read() {
                    ComposerCard {
                        div { class: "flex items-center justify-center py-10",
                            div { class: "animate-pulse text-muted-foreground flex items-center gap-2 text-sm",
                                RadioIcon { class: "w-5 h-5".to_string() }
                                "Loading server list…"
                            }
                        }
                    }
                } else {
                    if let Some(err) = error.read().as_ref() {
                        div { class: "p-3.5 bg-destructive/10 border border-destructive/25 rounded-xl text-destructive text-sm",
                            "{err}"
                        }
                    }

                    ComposerCard {
                        title: Some("Configured Servers (Kind 10112)".to_string()),
                        description: Some(
                            "Your primary server (top of list) is used by default when starting a new audio Nest.".to_string(),
                        ),
                        if servers.read().is_empty() {
                            div { class: "py-6 text-center space-y-3",
                                p { class: "text-sm text-muted-foreground",
                                    "No MoQ audio servers configured yet."
                                }
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-full bg-primary/12 text-primary hover:bg-primary/20 text-xs font-semibold transition cursor-pointer",
                                    onclick: handle_add_default,
                                    PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Add Default Public Server (nostrnests.com)"
                                }
                            }
                        } else {
                            div { class: "divide-y divide-border/70 border border-border rounded-xl overflow-hidden",
                                for (i, server) in servers.read().iter().enumerate() {
                                    {
                                        let auth_for_probe = server.auth_url.clone();
                                        let status = health_map.read().get(&server.auth_url).copied();
                                        rsx! {
                                            div {
                                                key: "srv-{i}-{server.relay_url}",
                                                class: "flex items-center justify-between gap-2 px-3.5 py-3 bg-card",
                                                div { class: "min-w-0 flex-1",
                                                    div { class: "flex items-center gap-2",
                                                        if i == 0 {
                                                            span { class: "px-1.5 py-0.5 rounded text-[10px] font-bold bg-primary/15 text-primary uppercase shrink-0",
                                                                "Primary"
                                                            }
                                                        }
                                                        p { class: "text-sm font-medium text-foreground truncate", "{server.relay_url}" }
                                                    }
                                                    p { class: "text-xs text-muted-foreground font-mono truncate mt-0.5", "{server.auth_url}" }
                                                }
                                                div { class: "flex items-center gap-1 shrink-0",
                                                    // Health status / check button
                                                    button {
                                                        r#type: "button",
                                                        title: "Test server reachability",
                                                        aria_label: "Test server reachability",
                                                        class: "p-1.5 rounded-lg hover:bg-accent transition cursor-pointer",
                                                        onclick: move |_| handle_probe_health(auth_for_probe.clone()),
                                                        match status {
                                                            Some(HealthStatus::Online) => rsx! {
                                                                CheckCircleIcon { class: "w-4 h-4 text-emerald-500".to_string() }
                                                            },
                                                            Some(HealthStatus::Offline) => rsx! {
                                                                XCircleIcon { class: "w-4 h-4 text-destructive".to_string() }
                                                            },
                                                            Some(HealthStatus::Checking) => rsx! {
                                                                RefreshIcon { class: "w-4 h-4 text-muted-foreground animate-spin".to_string() }
                                                            },
                                                            None => rsx! {
                                                                RefreshIcon { class: "w-4 h-4 text-muted-foreground".to_string() }
                                                            },
                                                        }
                                                    }
                                                    if i > 0 {
                                                        button {
                                                            r#type: "button",
                                                            aria_label: "Move server up",
                                                            title: "Move up",
                                                            class: "p-1.5 rounded-lg hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                                                            onclick: move |_| {
                                                                let mut current = servers.write();
                                                                if i > 0 && i < current.len() {
                                                                    current.swap(i, i - 1);
                                                                }
                                                            },
                                                            ChevronUpIcon { class: "w-4 h-4".to_string() }
                                                        }
                                                    }
                                                    if i + 1 < server_count {
                                                        button {
                                                            r#type: "button",
                                                            aria_label: "Move server down",
                                                            title: "Move down",
                                                            class: "p-1.5 rounded-lg hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer",
                                                            onclick: move |_| {
                                                                let mut current = servers.write();
                                                                if i + 1 < current.len() {
                                                                    current.swap(i, i + 1);
                                                                }
                                                            },
                                                            ChevronDownIcon { class: "w-4 h-4".to_string() }
                                                        }
                                                    }
                                                    button {
                                                        r#type: "button",
                                                        aria_label: "Remove server",
                                                        title: "Remove server",
                                                        class: "p-1.5 rounded-lg hover:bg-destructive/10 text-muted-foreground hover:text-destructive transition cursor-pointer",
                                                        onclick: move |_| {
                                                            let mut current = servers.write();
                                                            if i < current.len() {
                                                                current.remove(i);
                                                            }
                                                        },
                                                        TrashIcon { class: "w-4 h-4".to_string() }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    ComposerCard {
                        title: Some("Add Audio Server".to_string()),
                        ComposerField { label: "MoQ Relay URL".to_string(), required: true,
                            input {
                                r#type: "url",
                                class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                placeholder: "https://moq.nostrnests.com:4443",
                                value: "{relay_url}",
                                oninput: move |e| {
                                    let val = e.value();
                                    relay_url.set(val.clone());
                                    if !*auth_manually_edited.peek()
                                        && let Some(derived) = derive_auth_url(val.trim())
                                    {
                                        auth_url.set(derived);
                                    }
                                },
                            }
                        }
                        ComposerField { label: "Auth Server URL".to_string(), required: true,
                            helper: Some("Auto-derived from your MoQ relay URL by convention, or customize below.".to_string()),
                            input {
                                r#type: "url",
                                class: "w-full px-3.5 py-2.5 bg-background border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/40",
                                placeholder: "https://moq-auth.nostrnests.com",
                                value: "{auth_url}",
                                oninput: move |e| {
                                    auth_manually_edited.set(true);
                                    auth_url.set(e.value());
                                },
                            }
                        }
                        div { class: "flex flex-wrap items-center gap-2 pt-1",
                            button {
                                r#type: "button",
                                class: "px-4 py-2 bg-muted hover:bg-accent text-foreground text-sm font-semibold rounded-xl transition cursor-pointer",
                                onclick: handle_add,
                                "Add Server"
                            }
                            button {
                                r#type: "button",
                                class: "px-3.5 py-2 border border-border hover:bg-accent text-muted-foreground hover:text-foreground text-xs font-medium rounded-xl transition cursor-pointer",
                                onclick: handle_add_default,
                                "Use Public Default"
                            }
                        }
                    }

                    button {
                        r#type: "button",
                        class: "w-full py-3 bg-blue-500 hover:bg-blue-600 text-white font-semibold text-sm rounded-2xl transition disabled:opacity-50 cursor-pointer shadow-xs",
                        disabled: *is_saving.read() || servers.read().is_empty(),
                        onclick: handle_save,
                        if *is_saving.read() { "Saving Server List…" } else { "Save Server List" }
                    }
                }
            }
        }
    }
}
