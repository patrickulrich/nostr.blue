//! Modular Sites & Napplets Settings Card (`SettingsSitesSection`).
//!
//! Built strictly on semantic design tokens (`bg-card`, `border-border`,
//! `text-foreground`, `text-muted-foreground`) and `crates/icons` Lucide SVGs.

use dioxus::prelude::*;

use crate::components::icons::{
    ChevronRightAltIcon, GlobeIcon, ShieldIcon, SparklesIcon, TrashIcon,
};
use crate::routes::Route;
use crate::stores::nsite::{
    cache_stats, clear_site_blob_cache, evict_site_cache, revoke_all_site_permissions,
    revoke_site_permissions, update_nsite_prefs, NSITE_PREFS,
};

fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

#[component]
pub fn SettingsSitesSection() -> Element {
    let prefs = NSITE_PREFS.read().clone();
    let mut stats_tick = use_signal(|| 0u32);
    let _tick = *stats_tick.read();
    let stats = cache_stats();
    let cap_bytes = prefs.max_cache_bytes();
    let usage_pct = if cap_bytes > 0 {
        ((stats.total_bytes as f64 / cap_bytes as f64) * 100.0).min(100.0)
    } else {
        0.0
    };

    let prefs_for_auto = prefs.clone();
    let prefs_for_host = prefs.clone();
    let prefs_for_cap = prefs.clone();

    rsx! {
        section { class: "bg-card border border-border rounded-2xl p-6 shadow-xs space-y-5",
            // Header
            div { class: "flex items-start justify-between gap-3 flex-wrap",
                div { class: "flex items-start gap-3 min-w-0",
                    div { class: "w-10 h-10 rounded-xl bg-cyan-500/12 border border-cyan-500/25 flex items-center justify-center shrink-0 text-cyan-500",
                        GlobeIcon { class: "w-5 h-5".to_string() }
                    }
                    div { class: "min-w-0",
                        div { class: "flex flex-wrap items-center gap-2",
                            h3 { class: "text-base font-semibold text-foreground",
                                "Sites, Napplets & Sandbox"
                            }
                            span { class: "px-2 py-0.5 rounded-full bg-muted text-muted-foreground text-[11px] font-medium",
                                "NIP-5A · NIP-5D"
                            }
                        }
                        p { class: "text-xs text-muted-foreground mt-1",
                            "Control the verified offline blob cache, pinned app prefetching, and per-site signing capabilities."
                        }
                    }
                }
                Link {
                    to: Route::SitesHome {},
                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl bg-muted hover:bg-accent text-xs font-semibold text-foreground transition shrink-0",
                    SparklesIcon { class: "w-3.5 h-3.5 text-cyan-500".to_string() }
                    "Open Sites Hub"
                    ChevronRightAltIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                }
            }

            // Offline Verified Blob Cache usage & cap
            div { class: "p-4 rounded-xl bg-muted/40 border border-border space-y-3",
                div { class: "flex items-center justify-between gap-2 flex-wrap",
                    div {
                        div { class: "text-sm font-medium text-foreground",
                            "Verified Offline Cache"
                        }
                        p { class: "text-xs text-muted-foreground",
                            "{format_bytes(stats.total_bytes)} used across {stats.blob_count} verified blobs ({stats.site_count} sites) · Cap {prefs.max_cache_mb} MB"
                        }
                    }
                    button {
                        r#type: "button",
                        disabled: stats.total_bytes == 0,
                        class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg border border-border bg-background hover:bg-destructive/10 hover:text-destructive hover:border-destructive/40 text-xs font-medium text-foreground transition disabled:opacity-40 cursor-pointer",
                        onclick: move |_| {
                            clear_site_blob_cache();
                            let next = *stats_tick.peek() + 1;
                            stats_tick.set(next);
                        },
                        TrashIcon { class: "w-3.5 h-3.5".to_string() }
                        "Clear Cache"
                    }
                }
                div { class: "h-2 rounded-full bg-muted overflow-hidden",
                    div {
                        class: "h-full rounded-full bg-cyan-500 transition-all",
                        style: "width: {usage_pct:.1}%;",
                    }
                }
                div { class: "flex items-center justify-between gap-3 flex-wrap pt-1",
                    span { class: "text-xs text-muted-foreground", "Cache limit:" }
                    div { class: "flex items-center gap-1.5",
                        for mb in [64u32, 128, 256, 512, 1024] {
                            {
                                let selected = prefs.max_cache_mb == mb;
                                let base = prefs_for_cap.clone();
                                rsx! {
                                    button {
                                        key: "cap-{mb}",
                                        r#type: "button",
                                        class: if selected {
                                            "px-2.5 py-1 rounded-lg bg-primary text-primary-foreground text-xs font-semibold cursor-pointer"
                                        } else {
                                            "px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-xs text-muted-foreground hover:text-foreground cursor-pointer"
                                        },
                                        onclick: move |_| {
                                            let mut next = base.clone();
                                            next.max_cache_mb = mb;
                                            spawn(async move {
                                                update_nsite_prefs(next).await;
                                            });
                                        },
                                        "{mb} MB"
                                    }
                                }
                            }
                        }
                    }
                }
                if !stats.per_site_bytes.is_empty() {
                    div { class: "pt-2 border-t border-border/60 space-y-1.5",
                        div { class: "text-[11px] font-semibold uppercase tracking-wider text-muted-foreground",
                            "Cached Sites"
                        }
                        for (sk, sz) in stats.per_site_bytes.iter() {
                            {
                                let sk_owned = sk.clone();
                                let label = prefs
                                    .pinned_sites
                                    .iter()
                                    .find(|p| p.site_key == *sk)
                                    .map(|p| p.title.clone())
                                    .unwrap_or_else(|| sk.clone());
                                rsx! {
                                    div {
                                        key: "cs-{sk}",
                                        class: "flex items-center justify-between gap-2 text-xs py-1",
                                        span { class: "truncate text-foreground font-medium", "{label}" }
                                        div { class: "flex items-center gap-2 shrink-0",
                                            span { class: "text-muted-foreground font-mono", "{format_bytes(*sz)}" }
                                            button {
                                                r#type: "button",
                                                class: "text-xs text-destructive hover:underline cursor-pointer",
                                                onclick: move |_| {
                                                    evict_site_cache(&sk_owned);
                                                    let next = *stats_tick.peek() + 1;
                                                    stats_tick.set(next);
                                                },
                                                "Evict"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Preferences toggles
            div { class: "space-y-2.5",
                label { class: "flex items-center justify-between gap-4 p-3.5 rounded-xl bg-muted/40 border border-border cursor-pointer",
                    div { class: "min-w-0",
                        div { class: "text-sm font-medium text-foreground",
                            "Auto-cache pinned sites for offline launch"
                        }
                        p { class: "text-xs text-muted-foreground mt-0.5",
                            "Automatically download & SHA-256 verify site bundles when you pin them to Fast Pass."
                        }
                    }
                    input {
                        r#type: "checkbox",
                        class: "h-4 w-4 rounded border-border accent-primary shrink-0 cursor-pointer",
                        checked: prefs.auto_prefetch_pinned,
                        onchange: move |evt| {
                            let mut next = prefs_for_auto.clone();
                            next.auto_prefetch_pinned = evt.checked();
                            spawn(async move {
                                update_nsite_prefs(next).await;
                            });
                        },
                    }
                }

                label { class: "flex items-center justify-between gap-4 p-3.5 rounded-xl bg-muted/40 border border-border cursor-pointer",
                    div { class: "min-w-0",
                        div { class: "text-sm font-medium text-foreground",
                            "Open NIP-5A / NIP-5D links inside nostr.blue"
                        }
                        p { class: "text-xs text-muted-foreground mt-0.5",
                            "Launch decentralized sites and games in the sandboxed in-app browser with signer support instead of external gateways."
                        }
                    }
                    input {
                        r#type: "checkbox",
                        class: "h-4 w-4 rounded border-border accent-primary shrink-0 cursor-pointer",
                        checked: prefs.prefer_in_app_host,
                        onchange: move |evt| {
                            let mut next = prefs_for_host.clone();
                            next.prefer_in_app_host = evt.checked();
                            spawn(async move {
                                update_nsite_prefs(next).await;
                            });
                        },
                    }
                }
            }

            // Granted per-site capability permissions
            div { class: "space-y-2.5 pt-2 border-t border-border/70",
                div { class: "flex items-center justify-between gap-2",
                    div { class: "flex items-center gap-1.5 text-sm font-medium text-foreground",
                        ShieldIcon { class: "w-4 h-4 text-primary".to_string() }
                        span { "Granted App Permissions ({prefs.permissions.len()})" }
                    }
                    if !prefs.permissions.is_empty() {
                        button {
                            r#type: "button",
                            class: "text-xs font-semibold text-destructive hover:underline cursor-pointer",
                            onclick: move |_| {
                                spawn(async move {
                                    revoke_all_site_permissions().await;
                                });
                            },
                            "Revoke All"
                        }
                    }
                }
                if prefs.permissions.is_empty() {
                    p { class: "text-xs text-muted-foreground",
                        "No sites have saved permissions yet. Sandboxed apps always ask before accessing your pubkey, signing events, encrypting data, or requesting payments."
                    }
                } else {
                    div { class: "space-y-2",
                        for grant in prefs.permissions.iter() {
                            {
                                let sk = grant.site_key.clone();
                                let mut summary_parts = grant.allowed_methods.clone();
                                for k in &grant.allowed_kinds {
                                    summary_parts.push(format!("signEvent:{k}"));
                                }
                                let summary = summary_parts.join(", ");
                                rsx! {
                                    div {
                                        key: "perm-{grant.site_key}",
                                        class: "p-3 rounded-xl border border-border bg-background flex items-center justify-between gap-3",
                                        div { class: "min-w-0",
                                            div { class: "text-xs font-semibold text-foreground truncate",
                                                "{grant.site_title}"
                                            }
                                            div { class: "text-[11px] text-muted-foreground font-mono truncate mt-0.5",
                                                "{summary}"
                                            }
                                        }
                                        button {
                                            r#type: "button",
                                            class: "px-2.5 py-1 rounded-lg border border-border hover:bg-destructive/10 hover:text-destructive text-xs font-medium transition cursor-pointer shrink-0",
                                            onclick: move |_| {
                                                let key = sk.clone();
                                                spawn(async move {
                                                    revoke_site_permissions(&key).await;
                                                });
                                            },
                                            "Revoke"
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
