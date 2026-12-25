//! Reusable Blossom Server Manager (BUD-01 / BUD-03 / BUD-05 / BUD-13 / Local Cache).
//!
//! Works in two modes:
//! 1. **Live mode** (`draft_servers: None`): reads/mutates `BLOSSOM_SERVERS`, lets
//!    the user reorder priority, set a designated BUD-05 trusted processing server,
//!    probe real BUD-01 `OPTIONS` capabilities + RTT health, and publish `kind 10063`.
//! 2. **Draft mode** (`draft_servers: Some(Signal<Vec<String>>)`): edits a staged
//!    server list (used by `/welcome` Step 5) before committing and publishing
//!    `kind 10063` at onboarding completion.

use dioxus::prelude::*;

use crate::components::icons::{
    AlertTriangleIcon, CheckCircleIcon, CheckIcon, ChevronDownIcon, ChevronUpIcon, CloudIcon,
    GlobeIcon, PlusIcon, RefreshIcon, ShieldIcon, SparklesIcon, StarFilledIcon, StarIcon,
    TrashIcon,
};
use crate::stores::auth_store;
use crate::stores::media::blossom_store::{
    self, BlossomServersStoreStoreExt, LocalCacheStatus, ServerHealth, BLOSSOM_PREFS,
    BLOSSOM_SERVERS, BLOSSOM_SERVERS_REMOTE_FOUND, LOCAL_BLOSSOM_CACHE_URL, LOCAL_CACHE_STATUS,
    RECOMMENDED_SERVER_PRESETS,
};
use crate::utils::format::display_server_url;

#[component]
pub fn BlossomServerManager(
    /// When `Some`, edits this staged list instead of writing straight to `BLOSSOM_SERVERS`.
    #[props(default)]
    draft_servers: Option<Signal<Vec<String>>>,
    /// Compact density (used inside `/welcome` and `/settings`).
    #[props(default = false)]
    compact: bool,
    /// Show the Publish `kind 10063` action bar (only applies in live mode).
    #[props(default = true)]
    show_publish: bool,
    /// Show the Local Blossom Cache (`http://127.0.0.1:24242`) card when supported.
    #[props(default = true)]
    show_local_cache_card: bool,
) -> Element {
    let is_draft = draft_servers.is_some();
    let is_authenticated = auth_store::is_authenticated();

    let servers: Vec<String> = match draft_servers {
        Some(sig) => sig.read().clone(),
        None => BLOSSOM_SERVERS.resolve().data().read().clone(),
    };
    let remote_found = *BLOSSOM_SERVERS_REMOTE_FOUND.read();
    let blossom_prefs = BLOSSOM_PREFS.read().clone();
    let local_cache_status = *LOCAL_CACHE_STATUS.read();

    let mut custom_url = use_signal(String::new);
    let mut url_error = use_signal(|| None::<String>);
    let mut publish_status = use_signal(|| None::<Result<String, String>>);
    let mut probing_all = use_signal(|| false);

    // Single-flight probe action for custom URL addition (auto-cancels superseded probes).
    let mut probe_and_add = use_action(move |raw_input: String| async move {
        let normalized = crate::utils::validation::validate_blossom_server_url(&raw_input)
            .map_err(std::io::Error::other)?;
        let info = blossom_store::probe_server(&normalized).await;
        Ok::<(String, blossom_store::ServerHealthInfo), std::io::Error>((normalized, info))
    });

    // Probe local cache once on mount if enabled and still Unknown.
    use_effect(move || {
        if show_local_cache_card
            && *LOCAL_CACHE_STATUS.peek() == LocalCacheStatus::Unknown
            && BLOSSOM_PREFS.peek().use_local_blossom_cache
        {
            spawn(async move {
                let _ = blossom_store::probe_local_blossom_cache().await;
            });
        }
    });

    let mut add_validated = move |url: String| {
        let normalized = match crate::utils::validation::validate_blossom_server_url(&url) {
            Ok(v) => v,
            Err(e) => {
                url_error.set(Some(e));
                return;
            }
        };
        url_error.set(None);
        if let Some(mut sig) = draft_servers {
            let mut list = sig.write();
            if !list.iter().any(|s| s.eq_ignore_ascii_case(&normalized)) {
                list.push(normalized.clone());
            }
        } else {
            let _ = blossom_store::add_server(normalized.clone());
        }
        spawn(async move {
            let _ = blossom_store::probe_server(&normalized).await;
        });
    };

    let remove_url = move |url: String| {
        if let Some(mut sig) = draft_servers {
            let mut list = sig.write();
            if list.len() > 1 {
                list.retain(|s| !s.eq_ignore_ascii_case(&url));
            }
        } else {
            blossom_store::remove_server(&url);
        }
    };

    let promote_primary = move |url: String| {
        if let Some(mut sig) = draft_servers {
            let mut list = sig.write();
            if let Some(pos) = list.iter().position(|s| s.eq_ignore_ascii_case(&url)) {
                let item = list.remove(pos);
                list.insert(0, item);
            }
        } else {
            blossom_store::set_as_preferred(&url);
        }
    };

    let move_up = move |url: String| {
        if let Some(mut sig) = draft_servers {
            let mut list = sig.write();
            if let Some(pos) = list.iter().position(|s| s.eq_ignore_ascii_case(&url))
                && pos > 0
            {
                list.swap(pos, pos - 1);
            }
        } else {
            blossom_store::move_server_up(&url);
        }
    };

    let move_down = move |url: String| {
        if let Some(mut sig) = draft_servers {
            let mut list = sig.write();
            if let Some(pos) = list.iter().position(|s| s.eq_ignore_ascii_case(&url))
                && pos + 1 < list.len()
            {
                list.swap(pos, pos + 1);
            }
        } else {
            blossom_store::move_server_down(&url);
        }
    };

    let handle_add_custom = move |_| {
        let raw = custom_url.read().trim().to_string();
        if raw.is_empty() {
            url_error.set(Some("Enter an https:// Blossom server URL".to_string()));
            return;
        }
        match crate::utils::validation::validate_blossom_server_url(&raw) {
            Ok(normalized) => {
                url_error.set(None);
                custom_url.set(String::new());
                if let Some(mut sig) = draft_servers {
                    let mut list = sig.write();
                    if !list.iter().any(|s| s.eq_ignore_ascii_case(&normalized)) {
                        list.push(normalized.clone());
                    }
                } else {
                    let _ = blossom_store::add_server(normalized.clone());
                }
                probe_and_add.call(normalized);
            }
            Err(e) => {
                url_error.set(Some(e));
            }
        }
    };

    let servers_for_probe = servers.clone();
    let handle_probe_all = move |_| {
        if *probing_all.peek() {
            return;
        }
        let targets = servers_for_probe.clone();
        probing_all.set(true);
        spawn(async move {
            let futs = targets.iter().map(|s| blossom_store::probe_server(s));
            let _ = futures::future::join_all(futs).await;
            probing_all.set(false);
        });
    };

    let handle_publish = move |_| {
        spawn(async move {
            publish_status.set(Some(Ok("Publishing kind 10063 server list…".to_string())));
            match blossom_store::publish_user_servers().await {
                Ok(_) => {
                    publish_status.set(Some(Ok(
                        "Published Blossom server list (kind 10063) to your relays.".to_string(),
                    )));
                }
                Err(e) => {
                    publish_status.set(Some(Err(e)));
                }
            }
        });
    };

    let show_local_cache = show_local_cache_card && !crate::stores::media::blossom_uri::is_https_page();

    rsx! {
        div { class: if compact { "space-y-3" } else { "space-y-4" },
            // Header toolbar with server count + Probe All
            div { class: "flex flex-wrap items-center justify-between gap-2",
                div { class: "flex items-center gap-2 text-xs text-muted-foreground",
                    span { class: "font-medium text-foreground",
                        "{servers.len()} configured"
                    }
                    if !is_draft && is_authenticated {
                        if remote_found {
                            span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 border border-emerald-500/20 font-medium",
                                CheckCircleIcon { class: "w-3 h-3".to_string() }
                                "kind 10063 synced"
                            }
                        } else {
                            span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full bg-amber-500/12 text-amber-600 dark:text-amber-400 border border-amber-500/20 font-medium",
                                AlertTriangleIcon { class: "w-3 h-3".to_string() }
                                "Using local fallback — publish to sync"
                            }
                        }
                    }
                }
                button {
                    r#type: "button",
                    class: "inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer disabled:opacity-50",
                    disabled: *probing_all.read(),
                    onclick: handle_probe_all,
                    RefreshIcon {
                        class: if *probing_all.read() {
                            "w-3.5 h-3.5 animate-spin".to_string()
                        } else {
                            "w-3.5 h-3.5".to_string()
                        },
                    }
                    if *probing_all.read() { "Probing…" } else { "Check Health & BUDs" }
                }
            }

            // Priority-ordered server list (BUD-03 tag order = upload & mirror priority)
            div { class: "space-y-2",
                for (idx, srv) in servers.iter().enumerate() {
                    {
                        let srv_url = srv.clone();
                        let srv_host = display_server_url(&srv_url);
                        let health_info = blossom_store::servers::get_server_health(&srv_url);
                        let is_primary = idx == 0;
                        let is_trusted_bud05 = blossom_prefs
                            .trusted_media_server
                            .as_deref()
                            .is_some_and(|t| t.eq_ignore_ascii_case(&srv_url));
                        let total = servers.len();
                        let srv_up = srv_url.clone();
                        let srv_down = srv_url.clone();
                        let srv_prom = srv_url.clone();
                        let srv_rem = srv_url.clone();
                        let srv_probe = srv_url.clone();
                        let srv_bud05 = srv_url.clone();
                        let prefs_for_bud05 = blossom_prefs.clone();

                        let (dot_cls, health_label) = match health_info.as_ref().map(|h| &h.health) {
                            Some(ServerHealth::Online { rtt_ms }) => (
                                "bg-emerald-500",
                                format!("Online · {rtt_ms}ms"),
                            ),
                            Some(ServerHealth::Slow { rtt_ms }) => (
                                "bg-amber-500",
                                format!("Slow · {rtt_ms}ms"),
                            ),
                            Some(ServerHealth::Checking) => (
                                "bg-blue-500 animate-pulse",
                                "Probing…".to_string(),
                            ),
                            Some(ServerHealth::Offline { reason }) => (
                                "bg-red-500",
                                format!("Offline ({reason})"),
                            ),
                            _ => ("bg-muted-foreground/40", "Not probed".to_string()),
                        };

                        let caps = health_info.as_ref().map(|h| &h.capabilities);

                        rsx! {
                            div {
                                key: "{srv_url}",
                                class: if is_primary {
                                    "rounded-xl border border-primary/40 bg-primary/[0.04] p-3 space-y-2 transition"
                                } else {
                                    "rounded-xl border border-border bg-card/70 p-3 space-y-2 transition"
                                },
                                div { class: "flex items-start justify-between gap-2",
                                    div { class: "min-w-0 flex-1 space-y-1",
                                        div { class: "flex flex-wrap items-center gap-1.5",
                                            span {
                                                class: "inline-block w-2 h-2 rounded-full shrink-0 {dot_cls}",
                                                title: "{health_label}",
                                            }
                                            span { class: "text-sm font-semibold text-foreground font-mono truncate",
                                                "{srv_host}"
                                            }
                                            if is_primary {
                                                span { class: "inline-flex items-center gap-1 px-1.5 py-0.5 rounded-md bg-primary/15 text-primary text-[11px] font-semibold",
                                                    StarFilledIcon { class: "w-3 h-3".to_string() }
                                                    "Primary"
                                                }
                                            } else {
                                                span { class: "px-1.5 py-0.5 rounded-md bg-muted text-muted-foreground text-[11px] font-medium",
                                                    "Mirror #{idx + 1}"
                                                }
                                            }
                                            if !is_draft && is_trusted_bud05 {
                                                span { class: "inline-flex items-center gap-1 px-1.5 py-0.5 rounded-md bg-violet-500/15 text-violet-600 dark:text-violet-400 text-[11px] font-medium",
                                                    SparklesIcon { class: "w-3 h-3".to_string() }
                                                    "BUD-05 Processor"
                                                }
                                            }
                                        }
                                        div { class: "flex flex-wrap items-center gap-1.5 text-[11px] text-muted-foreground",
                                            span { "{health_label}" }
                                            if let Some(c) = caps {
                                                if c.reachable {
                                                    if c.bud02_put_upload {
                                                        span { class: "px-1.5 py-0.5 rounded bg-muted text-foreground/80 font-mono", "BUD-02" }
                                                    }
                                                    if c.bud04_put_mirror {
                                                        span { class: "px-1.5 py-0.5 rounded bg-muted text-foreground/80 font-mono", "BUD-04" }
                                                    }
                                                    if c.bud05_put_media {
                                                        span { class: "px-1.5 py-0.5 rounded bg-violet-500/12 text-violet-600 dark:text-violet-400 font-mono", "BUD-05" }
                                                    }
                                                    if c.bud06_head_upload {
                                                        span { class: "px-1.5 py-0.5 rounded bg-muted text-foreground/80 font-mono", "BUD-06" }
                                                    }
                                                    if c.bud09_put_report {
                                                        span { class: "px-1.5 py-0.5 rounded bg-muted text-foreground/80 font-mono", "BUD-09" }
                                                    }
                                                    if c.bud13_put_hash || c.bud13_post_mirror {
                                                        span { class: "px-1.5 py-0.5 rounded bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 font-mono", "BUD-13" }
                                                    }
                                                    if c.bud12_list {
                                                        span { class: "px-1.5 py-0.5 rounded bg-muted text-foreground/80 font-mono", "List" }
                                                    }
                                                }
                                            }
                                        }
                                    }

                                    // Priority & management action controls
                                    div { class: "flex items-center gap-1 shrink-0",
                                        button {
                                            r#type: "button",
                                            title: "Probe health & capabilities",
                                            aria_label: "Probe server",
                                            class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                            onclick: move |_| {
                                                let target = srv_probe.clone();
                                                spawn(async move {
                                                    let _ = blossom_store::probe_server(&target).await;
                                                });
                                            },
                                            RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                                        }
                                        if !is_primary {
                                            button {
                                                r#type: "button",
                                                title: "Make primary upload server",
                                                aria_label: "Set as primary",
                                                class: "p-1.5 rounded-lg text-muted-foreground hover:text-primary hover:bg-primary/10 transition cursor-pointer",
                                                onclick: move |_| promote_primary(srv_prom.clone()),
                                                StarIcon { class: "w-3.5 h-3.5".to_string() }
                                            }
                                        }
                                        if total > 1 {
                                            button {
                                                r#type: "button",
                                                title: "Move up in priority",
                                                aria_label: "Move server up",
                                                disabled: idx == 0,
                                                class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent disabled:opacity-30 transition cursor-pointer",
                                                onclick: move |_| move_up(srv_up.clone()),
                                                ChevronUpIcon { class: "w-3.5 h-3.5".to_string() }
                                            }
                                            button {
                                                r#type: "button",
                                                title: "Move down in priority",
                                                aria_label: "Move server down",
                                                disabled: idx + 1 >= total,
                                                class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent disabled:opacity-30 transition cursor-pointer",
                                                onclick: move |_| move_down(srv_down.clone()),
                                                ChevronDownIcon { class: "w-3.5 h-3.5".to_string() }
                                            }
                                            button {
                                                r#type: "button",
                                                title: "Remove server",
                                                aria_label: "Remove server",
                                                class: "p-1.5 rounded-lg text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer",
                                                onclick: move |_| remove_url(srv_rem.clone()),
                                                TrashIcon { class: "w-3.5 h-3.5".to_string() }
                                            }
                                        }
                                    }
                                }

                                // Optional BUD-05 trusted media processor toggle in full live mode
                                if !is_draft && !compact {
                                    div { class: "flex items-center justify-between pt-1.5 border-t border-border/60 text-[11px]",
                                        span { class: "text-muted-foreground",
                                            "Trust this server for BUD-05 media optimization"
                                        }
                                        button {
                                            r#type: "button",
                                            class: if is_trusted_bud05 {
                                                "px-2 py-0.5 rounded-md bg-violet-500/15 text-violet-600 dark:text-violet-400 font-semibold cursor-pointer"
                                            } else {
                                                "px-2 py-0.5 rounded-md border border-border text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                                            },
                                            onclick: move |_| {
                                                let mut next = prefs_for_bud05.clone();
                                                if is_trusted_bud05 {
                                                    next.trusted_media_server = None;
                                                } else {
                                                    next.trusted_media_server = Some(srv_bud05.clone());
                                                }
                                                spawn(async move {
                                                    blossom_store::update_blossom_prefs(next).await;
                                                });
                                            },
                                            if is_trusted_bud05 { "Trusted Processor ✓" } else { "Set as Processor" }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Quick-add recommended presets (neutral hostnames)
            div { class: "space-y-1.5",
                p { class: "text-xs font-medium text-muted-foreground",
                    "Quick-add public Blossom servers"
                }
                div { class: "flex flex-wrap gap-1.5",
                    for preset in RECOMMENDED_SERVER_PRESETS {
                        {
                            let already_added = servers
                                .iter()
                                .any(|s| s.eq_ignore_ascii_case(preset.url));
                            let url = preset.url.to_string();
                            rsx! {
                                button {
                                    key: "{preset.url}",
                                    r#type: "button",
                                    disabled: already_added,
                                    title: "{preset.summary}",
                                    class: if already_added {
                                        "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs border border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-emerald-300 font-medium cursor-default"
                                    } else {
                                        "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs border border-border bg-background hover:border-primary/50 hover:bg-accent text-foreground transition cursor-pointer"
                                    },
                                    onclick: move |_| add_validated(url.clone()),
                                    if already_added {
                                        CheckIcon { class: "w-3 h-3".to_string() }
                                    } else {
                                        PlusIcon { class: "w-3 h-3 text-primary".to_string() }
                                    }
                                    span { class: "font-mono", "{preset.host_label}" }
                                }
                            }
                        }
                    }
                }
            }

            // Custom HTTPS Blossom server URL input
            div { class: "space-y-1.5",
                div { class: "flex gap-2",
                    input {
                        r#type: "url",
                        class: "flex-1 min-w-0 px-3 py-2 text-sm font-mono rounded-xl border border-border bg-background text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                        placeholder: "https://your-blossom-server.example",
                        value: "{custom_url}",
                        oninput: move |e| {
                            custom_url.set(e.value());
                            url_error.set(None);
                        },
                    }
                    button {
                        r#type: "button",
                        disabled: probe_and_add.pending(),
                        class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-semibold transition cursor-pointer disabled:opacity-50 shrink-0",
                        onclick: handle_add_custom,
                        PlusIcon { class: "w-3.5 h-3.5".to_string() }
                        if probe_and_add.pending() { "Probing…" } else { "Add Server" }
                    }
                }
                if let Some(err) = url_error.read().as_ref() {
                    div { class: "flex items-center gap-1.5 text-xs text-destructive",
                        AlertTriangleIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                        span { "{err}" }
                    }
                }
            }

            // Local Blossom Cache daemon card (`http://127.0.0.1:24242`)
            if show_local_cache && !is_draft {
                div { class: "rounded-xl border border-border bg-muted/35 p-3 flex items-center justify-between gap-3 flex-wrap",
                    div { class: "flex items-start gap-2.5 min-w-0",
                        div { class: "w-8 h-8 rounded-lg bg-background border border-border flex items-center justify-center shrink-0 text-primary",
                            CloudIcon { class: "w-4 h-4".to_string() }
                        }
                        div { class: "min-w-0",
                            div { class: "flex items-center gap-2 flex-wrap",
                                span { class: "text-xs font-semibold text-foreground",
                                    "Local Blossom Cache"
                                }
                                span { class: "font-mono text-[11px] text-muted-foreground",
                                    "{LOCAL_BLOSSOM_CACHE_URL}"
                                }
                                {
                                    let (badge_cls, badge_txt) = match local_cache_status {
                                        LocalCacheStatus::Available => (
                                            "bg-emerald-500/15 text-emerald-600 dark:text-emerald-400",
                                            "Detected",
                                        ),
                                        LocalCacheStatus::Unavailable => (
                                            "bg-muted text-muted-foreground",
                                            "Not running",
                                        ),
                                        LocalCacheStatus::Disabled => (
                                            "bg-muted text-muted-foreground",
                                            "Disabled",
                                        ),
                                        LocalCacheStatus::Unknown => (
                                            "bg-muted text-muted-foreground",
                                            "Unchecked",
                                        ),
                                    };
                                    rsx! {
                                        span { class: "px-1.5 py-0.5 rounded-md text-[10px] font-semibold {badge_cls}",
                                            "{badge_txt}"
                                        }
                                    }
                                }
                            }
                            p { class: "text-[11px] text-muted-foreground mt-0.5",
                                "Serve media and nsite blobs from a local Blossom cache daemon first for instant loads."
                            }
                        }
                    }
                    div { class: "flex items-center gap-2 shrink-0",
                        button {
                            r#type: "button",
                            class: "px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer",
                            onclick: move |_| {
                                spawn(async move {
                                    let _ = blossom_store::probe_local_blossom_cache().await;
                                });
                            },
                            "Probe"
                        }
                        label { class: "inline-flex items-center gap-1.5 text-xs font-medium text-foreground cursor-pointer",
                            input {
                                r#type: "checkbox",
                                class: "h-4 w-4 rounded border-border accent-primary cursor-pointer",
                                checked: blossom_prefs.use_local_blossom_cache,
                                onchange: move |evt| {
                                    let mut next = blossom_prefs.clone();
                                    next.use_local_blossom_cache = evt.checked();
                                    spawn(async move {
                                        blossom_store::update_blossom_prefs(next).await;
                                        let _ = blossom_store::probe_local_blossom_cache().await;
                                    });
                                },
                            }
                            "Use"
                        }
                    }
                }
            }

            // Publish kind 10063 bar (live mode + signed-in only)
            if !is_draft && show_publish && is_authenticated {
                div { class: "pt-2 border-t border-border/70 flex flex-wrap items-center justify-between gap-2",
                    div { class: "flex items-center gap-1.5 text-xs text-muted-foreground",
                        ShieldIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                        span { "Order sets upload & failover priority (BUD-03 / NIP-B7)." }
                    }
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1.5 px-3.5 py-2 rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-semibold transition cursor-pointer",
                        onclick: handle_publish,
                        GlobeIcon { class: "w-3.5 h-3.5".to_string() }
                        "Publish Server List (kind 10063)"
                    }
                }
                if let Some(res) = publish_status.read().as_ref() {
                    match res {
                        Ok(msg) => rsx! {
                            div { class: "p-2.5 rounded-xl bg-emerald-500/10 border border-emerald-500/25 text-emerald-700 dark:text-emerald-300 text-xs flex items-center gap-2",
                                CheckCircleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                span { "{msg}" }
                            }
                        },
                        Err(err) => rsx! {
                            div { class: "p-2.5 rounded-xl bg-destructive/10 border border-destructive/25 text-destructive text-xs flex items-center gap-2",
                                AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                                span { "{err}" }
                            }
                        },
                    }
                }
            }
        }
    }
}
