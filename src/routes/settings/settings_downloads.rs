//! Downloads settings: on-device download management for podcasts, music,
//! and offline `.pmtiles` map packs.

use super::catalog::SettingsCategory;
use super::shell::SettingsShell;
use crate::platform::map::BasemapStyle;
use crate::routes::{MapQuery, Route};
use crate::stores::downloads;
use crate::stores::settings_store::{self, AppSettingsStoreExt};
use dioxus::prelude::*;

#[component]
pub fn SettingsDownloads() -> Element {
    downloads::maps::ensure_map_packs_initialized();
    let state = downloads::store::DOWNLOADS.read().clone();
    let podcasts_bytes: u64 = state
        .items
        .iter()
        .filter(|i| i.kind == downloads::model::MediaKind::Podcast)
        .filter(|i| i.status == downloads::model::DownloadStatus::Completed)
        .map(|i| i.bytes_downloaded)
        .sum();
    let music_bytes: u64 = state
        .items
        .iter()
        .filter(|i| i.kind == downloads::model::MediaKind::Music)
        .filter(|i| i.status == downloads::model::DownloadStatus::Completed)
        .map(|i| i.bytes_downloaded)
        .sum();
    let scripture_bytes: u64 = state
        .items
        .iter()
        .filter(|i| i.kind == downloads::model::MediaKind::Scripture)
        .filter(|i| i.status == downloads::model::DownloadStatus::Completed)
        .map(|i| i.bytes_downloaded)
        .sum();
    let maps_bytes = downloads::maps::total_map_pack_bytes();
    let total_used = state.storage_used_bytes.saturating_add(maps_bytes);

    #[cfg(feature = "web")]
    let web_estimate = use_resource(move || async move {
        downloads::web_media::get_storage_estimate().await
    });

    let subtitle = if cfg!(feature = "native") {
        "Offline podcasts, music, scripture audio, and map packs stored on this device"
    } else {
        "Browser-local offline audio (OPFS) and .pmtiles map packs stored on this device"
    };

    rsx! {
        SettingsShell {
            active_category: SettingsCategory::System,
            page_title: "Offline Downloads".to_string(),
            page_subtitle: Some(subtitle.to_string()),
            back_to: Some(Route::SettingsSystem {}),

            // Storage breakdown
            div { class: "bg-background border border-border rounded-lg shadow-xs mb-6",
                div { class: "px-4 py-3 border-b border-border",
                    h2 { class: "text-lg font-semibold", "Storage" }
                }
                div { class: "p-4 space-y-3",
                    div { class: "flex justify-between text-sm",
                        span { "Used" }
                        span { class: "font-medium tabular-nums",
                            "{format_gb(total_used)}"
                        }
                    }
                    div { class: "flex flex-wrap gap-x-4 gap-y-1 text-xs text-muted-foreground",
                        span { "Podcasts: {format_gb(podcasts_bytes)}" }
                        span { "Music: {format_gb(music_bytes)}" }
                        span { "Scripture: {format_gb(scripture_bytes)}" }
                        span { "Offline Maps: {format_gb(maps_bytes)}" }
                    }
                    {
                        #[cfg(feature = "web")]
                        {
                            if let Some(Some((usage, quota))) = web_estimate.read().as_ref() {
                                if *quota > 0 {
                                    rsx! {
                                        div { class: "text-xs text-muted-foreground pt-1 border-t border-border/60",
                                            "Browser storage quota: {format_gb(*usage)} of {format_gb(*quota)} used"
                                        }
                                    }
                                } else {
                                    rsx! {}
                                }
                            } else {
                                rsx! {}
                            }
                        }
                        #[cfg(not(feature = "web"))]
                        {
                            rsx! {}
                        }
                    }
                }
            }

            OfflineMapsSection {}

            if cfg!(feature = "web") && !cfg!(feature = "native") {
                div { class: "bg-background border border-border rounded-lg shadow-xs mb-6 p-4 text-xs text-muted-foreground space-y-1.5",
                    div { class: "text-sm font-medium text-foreground", "Browser Offline Audio (OPFS)" }
                    if state.web_opfs_supported {
                        p {
                            "Manual downloads are saved directly in your browser's Origin Private File System. Some podcast hosts block browser CORS requests — for automatic background syncing and unrestricted host downloads, use the Android or Linux desktop app."
                        }
                    } else {
                        p {
                            "This browser does not support the Origin Private File System (OPFS). Offline audio downloads are available in modern Chromium/Firefox/Safari browsers or the Android and Linux desktop apps."
                        }
                    }
                }
            }

            {
                #[cfg(feature = "native")]
                {
                    let storage_cap_mb = state.settings.storage_cap_mb;
                    rsx! {
                        // Download policy (native)
                        div { class: "bg-background border border-border rounded-lg shadow-xs mb-6",
                            div { class: "px-4 py-3 border-b border-border",
                                h2 { class: "text-lg font-semibold", "Policy" }
                            }
                            div { class: "divide-y divide-border",
                                SettingToggle {
                                    label: "Enable downloads",
                                    description: "When off, no new downloads start; existing files stay available.",
                                    value: state.settings.enabled,
                                    onchange: move |v| {
                                        downloads::store::update_settings(|s| s.enabled = v);
                                    },
                                }
                                WifiOnlyToggle {}
                                SettingToggle {
                                    label: "Auto-delete played auto-downloads",
                                    description: "Remove auto-downloaded episodes after playback reaches 95%. Manual downloads are never auto-deleted.",
                                    value: state.settings.auto_delete_after_played,
                                    onchange: move |v| {
                                        downloads::store::update_settings(|s| s.auto_delete_after_played = v);
                                    },
                                }
                                if state.settings.auto_delete_after_played {
                                    SettingSlider {
                                        label: "Delete grace period (hours)",
                                        description: "Wait this many hours after finishing an episode before removing the auto-downloaded file.",
                                        value: state.settings.auto_delete_grace_hours,
                                        min: 0,
                                        max: 168,
                                        onchange: move |v| {
                                            downloads::store::update_settings(|s| s.auto_delete_grace_hours = v);
                                        },
                                    }
                                }
                                SettingToggle {
                                    label: "Save offline artwork",
                                    description: "Cache show and album cover art locally alongside downloaded audio.",
                                    value: state.settings.include_offline_artwork,
                                    onchange: move |v| {
                                        downloads::store::update_settings(|s| s.include_offline_artwork = v);
                                    },
                                }
                                SettingToggle {
                                    label: "Save chapters & transcripts",
                                    description: "Bundle episode JSON chapters and transcripts locally for offline listening.",
                                    value: state.settings.include_offline_extras,
                                    onchange: move |v| {
                                        downloads::store::update_settings(|s| s.include_offline_extras = v);
                                    },
                                }
                            }
                            div { class: "divide-y divide-border border-t border-border",
                                SettingSlider {
                                    label: "Episodes per show",
                                    description: "How many of the newest episodes to auto-download for each show with auto-download enabled (toggle it on the show's page).",
                                    value: state.settings.episodes_per_show,
                                    min: 0,
                                    max: 20,
                                    onchange: move |v| {
                                        downloads::store::update_settings(|s| s.episodes_per_show = v);
                                    },
                                }
                                SettingSlider {
                                    label: "Keep per show",
                                    description: "Retention: at most this many auto-downloaded episodes per show are kept — older ones are removed during sync. Manually downloaded episodes are never removed.",
                                    value: state.settings.keep_per_show,
                                    min: 1,
                                    max: 20,
                                    onchange: move |v| {
                                        downloads::store::update_settings(|s| s.keep_per_show = v);
                                    },
                                }
                                div { class: "p-4 space-y-2",
                                    div { class: "text-sm font-medium", "Auto-download storage cap" }
                                    div { class: "text-xs text-muted-foreground",
                                        "Maximum storage used by auto-downloads before oldest auto-downloads are cleaned up. Manual downloads are never evicted."
                                    }
                                    div { class: "flex flex-wrap gap-1.5 pt-1",
                                        for (label, cap) in [
                                            ("Unlimited", None),
                                            ("500 MB", Some(500u64)),
                                            ("1 GB", Some(1024u64)),
                                            ("2 GB", Some(2048u64)),
                                            ("5 GB", Some(5120u64)),
                                            ("10 GB", Some(10240u64)),
                                        ] {
                                            button {
                                                key: "{label}",
                                                r#type: "button",
                                                class: if storage_cap_mb == cap {
                                                    "px-2.5 py-1 rounded-lg text-xs font-medium bg-primary text-primary-foreground transition"
                                                } else {
                                                    "px-2.5 py-1 rounded-lg text-xs font-medium bg-muted text-muted-foreground hover:bg-accent transition"
                                                },
                                                onclick: move |_| {
                                                    downloads::store::update_settings(|s| s.storage_cap_mb = cap);
                                                },
                                                "{label}"
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        // Library sync (native)
                        div { class: "bg-background border border-border rounded-lg shadow-xs mb-6",
                            div { class: "px-4 py-3 border-b border-border flex items-center justify-between",
                                h2 { class: "text-lg font-semibold", "Library Sync" }
                                button {
                                    r#type: "button",
                                    class: "px-3 py-1.5 rounded-lg text-xs font-medium bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50",
                                    disabled: state.sync_running,
                                    onclick: move |_| {
                                        dioxus::prelude::spawn(async move {
                                            downloads::sync::sync_all_shows().await;
                                        });
                                    },
                                    if state.sync_running { "Syncing…" } else { "Sync now" }
                                }
                            }
                            div { class: "p-4 text-sm text-muted-foreground",
                                if let Some(ts) = state.last_sync_at {
                                    "Last synced {crate::utils::format::format_relative_time_or(ts * 1000, \"recently\")}"
                                } else {
                                    "Never synced. Subscribed feeds refresh automatically every 15 minutes."
                                }
                            }
                        }
                    }
                }
                #[cfg(not(feature = "native"))]
                {
                    rsx! {}
                }
            }

            // Downloads list (native + web OPFS)
            div { class: "bg-background border border-border rounded-lg shadow-xs mb-6",
                div { class: "px-4 py-3 border-b border-border flex items-center justify-between",
                    h2 { class: "text-lg font-semibold", "Audio Downloads" }
                    {
                        #[cfg(feature = "native")]
                        {
                            rsx! {
                                div { class: "flex gap-2",
                                    button {
                                        r#type: "button",
                                        class: "px-3 py-1.5 rounded-lg text-xs font-medium bg-muted text-muted-foreground hover:bg-accent",
                                        onclick: move |_| downloads::manager::resume_all(),
                                        "Resume all"
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-3 py-1.5 rounded-lg text-xs font-medium bg-muted text-muted-foreground hover:bg-accent",
                                        onclick: move |_| downloads::manager::pause_all(),
                                        "Pause all"
                                    }
                                }
                            }
                        }
                        #[cfg(not(feature = "native"))]
                        {
                            rsx! {}
                        }
                    }
                }
                if state.items.is_empty() {
                    div { class: "p-8 text-center text-muted-foreground text-sm",
                        "No audio downloads yet. Tap the download icon on any episode, track, or scripture chapter."
                    }
                } else {
                    div { class: "divide-y divide-border",
                        for item in &state.items {
                            div { key: "{item.id}", class: "p-3 flex items-center gap-3",
                                div { class: "flex-1 min-w-0",
                                    div { class: "text-sm font-medium truncate", "{item.track.title}" }
                                    div { class: "text-xs text-muted-foreground truncate",
                                        "{kind_label(item.kind)} · {item.track.artist} · {status_label(item.status)}"
                                        if let Some(ref err) = item.error {
                                            span { class: "text-red-500", " — {err}" }
                                        }
                                    }
                                    if let Some(p) = item.progress() {
                                        div { class: "h-1 bg-muted rounded-full overflow-hidden mt-1",
                                            div { class: "h-full bg-primary rounded-full", style: format!("width: {}%", (p * 100.0) as u32) }
                                        }
                                    }
                                }
                                div { class: "flex gap-1 shrink-0",
                                    match item.status {
                                        downloads::model::DownloadStatus::Downloading => rsx! {
                                            button {
                                                r#type: "button",
                                                class: "px-3 py-1.5 rounded-lg text-xs font-medium bg-muted hover:bg-accent",
                                                onclick: {
                                                    let id = item.id.clone();
                                                    move |_| downloads::store::pause_download(&id)
                                                },
                                                if cfg!(feature = "native") { "Pause" } else { "Cancel" }
                                            }
                                        },
                                        downloads::model::DownloadStatus::Paused => rsx! {
                                            button {
                                                r#type: "button",
                                                class: "px-3 py-1.5 rounded-lg text-xs font-medium bg-muted hover:bg-accent",
                                                onclick: {
                                                    let id = item.id.clone();
                                                    move |_| downloads::store::resume_download(&id)
                                                },
                                                "Resume"
                                            }
                                        },
                                        downloads::model::DownloadStatus::Failed => rsx! {
                                            button {
                                                r#type: "button",
                                                class: "px-3 py-1.5 rounded-lg text-xs font-medium bg-muted hover:bg-accent",
                                                onclick: {
                                                    let id = item.id.clone();
                                                    move |_| downloads::store::retry_download(&id)
                                                },
                                                "Retry"
                                            }
                                        },
                                        _ => rsx! { span { class: "text-xs text-muted-foreground tabular-nums",
                                            "{format_gb(item.bytes_downloaded)}"
                                        } },
                                    }
                                    button {
                                        r#type: "button",
                                        class: "px-3 py-1.5 rounded-lg text-xs font-medium bg-muted hover:bg-accent text-red-500",
                                        onclick: {
                                            let id = item.id.clone();
                                            move |_| downloads::store::delete_download(&id)
                                        },
                                        "Delete"
                                    }
                                }
                            }
                        }
                    }
                    div { class: "p-4 border-t border-border",
                        button {
                            r#type: "button",
                            class: "w-full px-4 py-2 rounded-lg text-sm font-medium bg-destructive/10 text-destructive hover:bg-destructive/20 transition",
                            onclick: move |_| downloads::store::delete_all_downloads(),
                            "Delete all audio downloads"
                        }
                    }
                }
            }
        }
    }
}

fn kind_label(kind: crate::stores::downloads::model::MediaKind) -> &'static str {
    use crate::stores::downloads::model::MediaKind;
    match kind {
        MediaKind::Podcast => "Podcast",
        MediaKind::Music => "Music",
        MediaKind::Scripture => "Scripture",
    }
}

#[cfg(feature = "native")]
#[component]
fn WifiOnlyToggle() -> Element {
    #[cfg(not(feature = "mobile_platform"))]
    {
        return rsx! {};
    }
    #[cfg(feature = "mobile_platform")]
    {
        let wifi_only = crate::stores::downloads::store::DOWNLOADS.read().settings.wifi_only;
        rsx! {
            SettingToggle {
                label: "Wi-Fi only",
                description: "Pause all downloads while on metered networks.",
                value: wifi_only,
                onchange: move |v| {
                    crate::stores::downloads::store::update_settings(|s| s.wifi_only = v);
                },
            }
        }
    }
}

#[cfg(feature = "native")]
#[component]
fn SettingSlider(
    label: String,
    description: String,
    value: u32,
    min: u32,
    max: u32,
    onchange: EventHandler<u32>,
) -> Element {
    rsx! {
        div { class: "p-4",
            div { class: "flex items-center justify-between",
                div { class: "text-sm font-medium", "{label}" }
                span { class: "text-sm font-semibold tabular-nums text-primary",
                    if value == 0 { "Off" } else { "{value}" }
                }
            }
            div { class: "text-xs text-muted-foreground mt-0.5", "{description}" }
            input {
                r#type: "range",
                aria_label: "{label}",
                class: "w-full mt-3 accent-primary",
                min: "{min}",
                max: "{max}",
                step: "1",
                value: "{value}",
                oninput: move |e: Event<FormData>| {
                    if let Ok(v) = e.value().parse::<u32>() {
                        onchange.call(v.clamp(min, max));
                    }
                },
            }
        }
    }
}

#[cfg(feature = "native")]
#[component]
fn SettingToggle(
    label: String,
    description: String,
    value: bool,
    onchange: EventHandler<bool>,
) -> Element {
    rsx! {
        div { class: "p-4 flex items-center justify-between gap-4",
            div { class: "min-w-0",
                div { class: "text-sm font-medium truncate", "{label}" }
                div { class: "text-xs text-muted-foreground mt-0.5", "{description}" }
            }
            button {
                class: if value {
                    "relative w-11 h-6 rounded-full bg-primary transition shrink-0"
                } else {
                    "relative w-11 h-6 rounded-full bg-muted transition shrink-0"
                },
                role: "switch",
                aria_checked: "{value}",
                onclick: move |_| onchange.call(!value),
                span {
                    class: if value {
                        "absolute top-0.5 left-[22px] w-5 h-5 rounded-full bg-white transition-all"
                    } else {
                        "absolute top-0.5 left-0.5 w-5 h-5 rounded-full bg-white transition-all"
                    },
                }
            }
        }
    }
}

fn status_label(status: crate::stores::downloads::model::DownloadStatus) -> &'static str {
    use crate::stores::downloads::model::DownloadStatus;
    match status {
        DownloadStatus::Queued => "Queued",
        DownloadStatus::Downloading => "Downloading",
        DownloadStatus::Paused => "Paused",
        DownloadStatus::Completed => "Downloaded",
        DownloadStatus::Failed => "Failed",
    }
}

#[component]
fn OfflineMapsSection() -> Element {
    downloads::maps::ensure_map_packs_initialized();
    let packs = downloads::maps::MAP_PACKS.read().clone();
    let progress = downloads::maps::MAP_DOWNLOAD_PROGRESS.read().clone();
    let active_basemap = settings_store::SETTINGS
        .resolve()
        .maps()
        .read()
        .basemap
        .clone();
    let mut url_input = use_signal(String::new);
    let mut name_input = use_signal(String::new);
    let mut status_msg = use_signal(String::new);
    let busy = progress.is_some();
    let total_bytes = downloads::maps::total_map_pack_bytes();

    rsx! {
        div { class: "bg-background border border-border rounded-lg shadow-xs mb-6",
            div { class: "px-4 py-3 border-b border-border flex items-center justify-between gap-2",
                div {
                    h2 { class: "text-lg font-semibold", "Offline Maps (.pmtiles)" }
                    p { class: "text-xs text-muted-foreground",
                        if cfg!(feature = "native") {
                            "Stored on this device ({format_gb(total_bytes)}). Works offline and with full proxy enabled."
                        } else {
                            "Stored locally in browser storage ({format_gb(total_bytes)}). Works offline and with full proxy enabled."
                        }
                    }
                }
                Link {
                    to: Route::Maps { query: MapQuery::default() },
                    class: "px-3 py-1.5 rounded-lg text-xs font-medium bg-secondary hover:bg-accent shrink-0",
                    "Open Maps"
                }
            }

            if let Some(prog) = progress {
                div { class: "p-4 border-b border-border space-y-1.5",
                    div { class: "flex justify-between text-xs",
                        span { class: "font-medium", "{prog.label}" }
                        span { class: "text-muted-foreground",
                            "{format_gb(prog.fetched_bytes)}"
                            if let Some(tot) = prog.total_bytes {
                                " / {format_gb(tot)}"
                            }
                        }
                    }
                    if let Some(tot) = prog.total_bytes.filter(|&t| t > 0) {
                        {
                            let pct = ((prog.fetched_bytes.min(tot) as f64 / tot as f64) * 100.0) as u32;
                            rsx! {
                                div { class: "h-1.5 bg-muted rounded-full overflow-hidden",
                                    div { class: "h-full bg-primary rounded-full transition-all", style: "width: {pct}%" }
                                }
                            }
                        }
                    }
                }
            }

            if packs.is_empty() {
                div { class: "p-6 text-center text-muted-foreground text-sm",
                    "No offline map packs yet. Import a .pmtiles file, download a regional .pmtiles URL below, or extract an area directly in Maps."
                }
            } else {
                div { class: "divide-y divide-border",
                    for pack in packs {
                        {
                            let is_active = matches!(&active_basemap, BasemapStyle::OfflinePack(id) if id == &pack.id);
                            let open_query = if let Some(b) = pack.bounds {
                                let mut q = MapQuery::pin(b.center(), pack.name.clone());
                                q.0.z = Some(pack.max_zoom.clamp(4, 14));
                                q
                            } else {
                                MapQuery::default()
                            };
                            let id_use = pack.id.clone();
                            let id_del = pack.id.clone();
                            let kind_label = if pack.is_raster() { "Raster" } else { "Vector" };
                            rsx! {
                                div { key: "{pack.id}", class: "p-3 flex flex-wrap items-center justify-between gap-3",
                                    div { class: "min-w-0 flex-1",
                                        div { class: "text-sm font-medium truncate flex items-center gap-2",
                                            "{pack.name}"
                                            if is_active {
                                                span { class: "px-2 py-0.5 rounded-full text-[11px] bg-primary/15 text-primary font-semibold", "Active" }
                                            }
                                        }
                                        div { class: "text-xs text-muted-foreground",
                                            "{kind_label} · z{pack.min_zoom}–{pack.max_zoom} · {format_gb(pack.bytes)}"
                                        }
                                    }
                                    div { class: "flex flex-wrap gap-1.5 shrink-0",
                                        if !is_active {
                                            button {
                                                class: "px-3 py-1.5 rounded-lg text-xs font-medium bg-primary text-primary-foreground hover:bg-primary/90",
                                                onclick: move |_| {
                                                    let id = id_use.clone();
                                                    spawn(async move {
                                                        if let Err(e) = downloads::maps::use_pack_as_basemap(id).await {
                                                            status_msg.set(e);
                                                        } else {
                                                            status_msg.set("Switched active basemap to offline pack.".into());
                                                        }
                                                    });
                                                },
                                                "Use Offline"
                                            }
                                        }
                                        Link {
                                            to: Route::Maps { query: open_query },
                                            class: "px-3 py-1.5 rounded-lg text-xs font-medium bg-muted hover:bg-accent",
                                            "Open"
                                        }
                                        button {
                                            class: "px-3 py-1.5 rounded-lg text-xs font-medium bg-muted hover:bg-accent text-red-500",
                                            onclick: move |_| {
                                                let id = id_del.clone();
                                                spawn(async move {
                                                    match downloads::maps::delete_pack(&id).await {
                                                        Ok(()) => status_msg.set("Offline map pack deleted.".into()),
                                                        Err(e) => status_msg.set(e),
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

            div { class: "p-4 border-t border-border space-y-3",
                div { class: "text-sm font-medium", "Add offline map pack" }
                div { class: "grid sm:grid-cols-2 gap-2",
                    input {
                        class: "rounded-lg bg-background border border-border px-3 py-2 text-sm min-w-0",
                        placeholder: "Pack name (e.g. Home City)",
                        value: "{name_input}",
                        oninput: move |e| name_input.set(e.value()),
                    }
                    input {
                        class: "rounded-lg bg-background border border-border px-3 py-2 text-sm min-w-0",
                        placeholder: "https://example.com/region.pmtiles",
                        value: "{url_input}",
                        oninput: move |e| url_input.set(e.value()),
                    }
                }
                div { class: "flex flex-wrap items-center gap-2",
                    button {
                        class: "px-3 py-2 rounded-lg text-xs font-medium bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50",
                        disabled: busy || url_input().trim().is_empty(),
                        onclick: move |_| {
                            let url = url_input().trim().to_string();
                            let name = {
                                let n = name_input().trim().to_string();
                                if n.is_empty() { "Downloaded map".to_string() } else { n }
                            };
                            status_msg.set(String::new());
                            spawn(async move {
                                match downloads::maps::download_direct_url(name, url).await {
                                    Ok(pack) => {
                                        url_input.set(String::new());
                                        name_input.set(String::new());
                                        status_msg.set(format!("Saved offline pack \"{}\".", pack.name));
                                    }
                                    Err(e) => status_msg.set(e),
                                }
                            });
                        },
                        "Download .pmtiles URL"
                    }
                    label {
                        class: "px-3 py-2 rounded-lg text-xs font-medium bg-secondary hover:bg-accent cursor-pointer",
                        "Import local .pmtiles file"
                        input {
                            r#type: "file",
                            accept: ".pmtiles,application/octet-stream",
                            class: "hidden",
                            disabled: busy,
                            onchange: move |evt: Event<FormData>| async move {
                                let files = evt.files();
                                let Some(file) = files.into_iter().next() else {
                                    return;
                                };
                                let filename = file.name();
                                let display_name = {
                                    let custom_name = name_input().trim().to_string();
                                    if !custom_name.is_empty() {
                                        custom_name
                                    } else {
                                        filename
                                            .strip_suffix(".pmtiles")
                                            .unwrap_or(&filename)
                                            .to_string()
                                    }
                                };
                                status_msg.set(String::new());
                                match file.read_bytes().await {
                                    Ok(bytes) => {
                                        match downloads::maps::import_local_bytes(
                                            display_name,
                                            bytes.to_vec(),
                                        )
                                        .await
                                        {
                                            Ok(pack) => {
                                                name_input.set(String::new());
                                                status_msg.set(format!("Imported \"{}\".", pack.name));
                                            }
                                            Err(e) => status_msg.set(e),
                                        }
                                    }
                                    Err(e) => status_msg.set(format!("Failed reading file: {e}")),
                                }
                            },
                        }
                    }
                }
                if !status_msg().is_empty() {
                    p { role: "status", class: "text-xs text-muted-foreground", "{status_msg}" }
                }
            }
        }
    }
}

fn format_gb(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.2} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    } else if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.0} KB", (bytes as f64 / 1024.0).max(if bytes > 0 { 1.0 } else { 0.0 }))
    }
}
