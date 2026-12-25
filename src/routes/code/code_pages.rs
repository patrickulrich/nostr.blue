//! NIP-5A Static Pages Directory
//!
//! Browse decentralized static websites (`Kind 35128` / `15128`) inside `CodeHubShell`
//! with `WotTogglePill`, `CodeAuthorRow` + `WotAuthorCue`, and mute/block filtering.
use crate::components::code::{CodeAuthorRow, CodeHubShell, CodeHubTab};
use crate::components::{icons, NoteFollowReportBanner};
use crate::hooks::{use_mute_block_cache, use_stale_guard};
use crate::services::pages;
use crate::stores::nostr_client;
use crate::stores::social::wot_store;
use crate::utils::nips::nip5a::{SiteManifest, DEFAULT_GATEWAY};
use dioxus::prelude::*;

#[component]
pub fn CodePages() -> Element {
    let mut manifests = use_signal(Vec::<SiteManifest>::new);
    let mut loading = use_signal(|| true);
    let mut error = use_signal(|| None::<String>);
    let mut search = use_signal(String::new);
    let mut wot_only = use_signal(|| false);
    let mut reload_tick = use_signal(|| 0u32);
    let (_, cached_blocked_users, _) = use_mute_block_cache();
    let stale_gen = use_stale_guard();

    use_effect(use_reactive(&reload_tick, move |_tick| {
        let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
        if !client_initialized {
            return;
        }
        let current_gen = stale_gen.bump();
        spawn(async move {
            loading.set(true);
            error.set(None);
            match pages::fetch_recent_pages(100).await {
                Ok(m) => {
                    if stale_gen.current() != current_gen {
                        return;
                    }
                    manifests.set(m);
                    loading.set(false);
                }
                Err(e) => {
                    if stale_gen.current() != current_gen {
                        return;
                    }
                    error.set(Some(e));
                    loading.set(false);
                }
            }
        });
    }));

    let wot_active = *wot_only.read();
    let blocked = cached_blocked_users.read().clone();

    rsx! {
        CodeHubShell {
            active_tab: CodeHubTab::Pages,
            wot_only: Some(wot_active),
            on_toggle_wot: Some(EventHandler::new(move |_| {
                wot_only.with_mut(|v| *v = !*v);
            })),
            on_search_change: Some(EventHandler::new(move |val: String| search.set(val))),
            div { class: "space-y-5",
                div { class: "rounded-2xl bg-card border border-border/60 shadow-xs p-4 flex items-center justify-between gap-3 flex-wrap",
                    div { class: "flex items-start gap-3",
                        div { class: "w-9 h-9 rounded-xl bg-primary/10 text-primary flex items-center justify-center shrink-0",
                            icons::GlobeIcon { class: "w-4.5 h-4.5".to_string() }
                        }
                        div {
                            h2 { class: "text-sm font-semibold text-foreground", "Static Pages (NIP-5A)" }
                            p { class: "text-xs text-muted-foreground mt-0.5",
                                "Decentralized Blossom-backed static sites deployed straight from Nostr repositories."
                            }
                        }
                    }
                    a {
                        href: "https://nsite.info/debug",
                        target: "_blank",
                        rel: "noopener noreferrer",
                        class: "inline-flex items-center gap-1 text-xs font-medium text-primary hover:underline",
                        "Debug Tool"
                        icons::ExternalLinkIcon { class: "w-3.5 h-3.5".to_string() }
                    }
                }

                if *loading.read() {
                    div { class: "grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-4 animate-pulse",
                        for i in 0..6 {
                            div { key: "{i}", class: "rounded-2xl bg-card border border-border/60 p-4 space-y-3",
                                div { class: "h-4 bg-muted rounded w-1/2" }
                                div { class: "h-3 bg-muted rounded w-5/6" }
                                div { class: "h-3 bg-muted rounded w-1/3" }
                            }
                        }
                    }
                } else if let Some(err) = error.read().as_ref() {
                    div { class: "nb-orb-surface rounded-2xl border border-destructive/30 p-8 text-center space-y-3",
                        p { class: "text-sm text-destructive", "{err}" }
                        button {
                            r#type: "button",
                            class: "px-4 py-2 text-xs font-semibold rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                            onclick: move |_| reload_tick.with_mut(|n| *n = n.wrapping_add(1)),
                            "Retry"
                        }
                    }
                } else {
                    {
                        let search_lower = search.read().trim().to_lowercase();
                        let all = manifests.read();
                        let total_loaded = all.len();
                        let filtered: Vec<_> = all
                            .iter()
                            .filter(|m| {
                                if let Some(ref set) = blocked
                                    && set.contains(&m.pubkey)
                                {
                                    return false;
                                }
                                if wot_active
                                    && wot_store::is_wot_active()
                                    && !wot_store::is_known_or_trusted(&m.pubkey)
                                {
                                    return false;
                                }
                                if search_lower.is_empty() {
                                    return true;
                                }
                                m.title
                                    .as_deref()
                                    .unwrap_or("")
                                    .to_lowercase()
                                    .contains(&search_lower)
                                    || m.description
                                        .as_deref()
                                        .unwrap_or("")
                                        .to_lowercase()
                                        .contains(&search_lower)
                                    || m.d_tag
                                        .as_deref()
                                        .unwrap_or("")
                                        .to_lowercase()
                                        .contains(&search_lower)
                            })
                            .cloned()
                            .collect();

                        if filtered.is_empty() {
                            rsx! {
                                div { class: "nb-orb-surface rounded-2xl border border-border/60 p-8 text-center space-y-3",
                                    icons::GlobeIcon { class: "w-8 h-8 text-muted-foreground mx-auto".to_string() }
                                    p { class: "text-sm text-muted-foreground", "No static pages found." }
                                    if wot_active && total_loaded > 0 {
                                        button {
                                            r#type: "button",
                                            class: "px-4 py-1.5 text-xs font-semibold rounded-full bg-primary text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                                            onclick: move |_| wot_only.set(false),
                                            "Show all"
                                        }
                                    }
                                }
                            }
                        } else {
                            rsx! {
                                div { class: "grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-4",
                                    for (idx, manifest) in filtered.into_iter().enumerate() {
                                        {
                                            let card_key = manifest
                                                .event_id
                                                .map(|id| id.to_hex())
                                                .unwrap_or_else(|| format!("{}-{idx}", manifest.pubkey));
                                            rsx! {
                                                PagesCard { key: "{card_key}", manifest }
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
fn PagesCard(manifest: SiteManifest) -> Element {
    let url = manifest.site_url(DEFAULT_GATEWAY);
    let title = manifest
        .title
        .clone()
        .unwrap_or_else(|| manifest.d_tag.clone().unwrap_or_else(|| "Static Site".to_string()));
    let description = manifest.description.clone().unwrap_or_default();
    let path_count = manifest.path_count();

    rsx! {
        div { class: "rounded-2xl bg-card border border-border/60 shadow-xs hover:border-primary/40 transition overflow-hidden flex flex-col",
            if let Some(eid) = manifest.event_id {
                NoteFollowReportBanner { event_id: eid.to_hex() }
            }
            div { class: "p-4 flex-1 flex flex-col gap-2.5",
                div { class: "flex items-start justify-between gap-2",
                    h3 { class: "font-semibold text-sm text-foreground truncate", "{title}" }
                    span { class: "text-xs text-muted-foreground px-2 py-0.5 rounded-full bg-muted shrink-0 tabular-nums",
                        "{path_count} file(s)"
                    }
                }
                if !description.is_empty() {
                    p { class: "text-xs text-muted-foreground line-clamp-2", "{description}" }
                }
                CodeAuthorRow {
                    pubkey: manifest.pubkey.clone(),
                    timestamp: Some(manifest.created_at),
                    show_wot_cue: true,
                    avatar_class: "w-4 h-4".to_string(),
                }
                div { class: "mt-auto pt-2 border-t border-border/50 flex items-center gap-1.5",
                    if let Some(href) = crate::utils::validation::safe_external_href(&url) {
                        a {
                            href: "{href}",
                            target: "_blank",
                            rel: "noopener noreferrer",
                            class: "inline-flex items-center gap-1 text-xs font-medium text-primary hover:underline truncate",
                            icons::ExternalLinkIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                            span { class: "truncate", "{url}" }
                        }
                    } else {
                        span { class: "text-xs text-muted-foreground truncate", "{url}" }
                    }
                }
            }
        }
    }
}
