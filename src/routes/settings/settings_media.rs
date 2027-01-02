//! Exemplary modular Media & Blossom Settings Card (`SettingsMediaSection`).
//!
//! Built strictly on semantic design tokens (`bg-card`, `border-border`,
//! `text-foreground`, `text-muted-foreground`) and `crates/icons` Lucide SVGs
//! (zero raw Tailwind gray backgrounds, zero emoji chrome).

use dioxus::prelude::*;

use crate::components::blossom_server_manager::BlossomServerManager;
use crate::components::icons::{ChevronRightAltIcon, CloudIcon, FlowerIcon, SparklesIcon};
use crate::routes::Route;
use crate::stores::media::blossom_store::{
    self, BlossomOptimizationMode, BLOSSOM_PREFS,
};
use crate::stores::settings_store::{self, AppSettingsStoreExt};

#[component]
pub fn SettingsMediaSection() -> Element {
    let prefs = BLOSSOM_PREFS.read().clone();
    let auto_mirror = *settings_store::SETTINGS.resolve().blossom_auto_mirror().read();

    rsx! {
        section { class: "bg-card border border-border rounded-2xl p-6 shadow-xs space-y-5",
            // Header
            div { class: "flex items-start justify-between gap-3 flex-wrap",
                div { class: "flex items-start gap-3 min-w-0",
                    div { class: "w-10 h-10 rounded-xl bg-primary/10 border border-primary/20 flex items-center justify-center shrink-0 text-primary",
                        FlowerIcon { class: "w-5 h-5".to_string() }
                    }
                    div { class: "min-w-0",
                        div { class: "flex flex-wrap items-center gap-2",
                            h3 { class: "text-base font-semibold text-foreground",
                                "Media & Blossom Storage"
                            }
                            span { class: "px-2 py-0.5 rounded-full bg-muted text-muted-foreground text-[11px] font-medium",
                                "NIP-B7 · BUD-01–13"
                            }
                        }
                        p { class: "text-xs text-muted-foreground mt-1",
                            "Manage your priority-ordered Blossom servers, BUD-05 optimization mode, automatic backup mirroring, and local cache."
                        }
                    }
                }
                Link {
                    to: Route::BlossomPage {},
                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl bg-muted hover:bg-accent text-xs font-semibold text-foreground transition shrink-0",
                    CloudIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                    "Open Blossom Library"
                    ChevronRightAltIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                }
            }

            // Upload Optimization Mode (synced in UserPrefsBlob)
            div { class: "space-y-2 pt-1 border-t border-border/70",
                div { class: "flex items-center gap-1.5 text-xs font-semibold text-foreground pt-2",
                    SparklesIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                    span { "Upload Processing Mode" }
                }
                div { class: "grid grid-cols-1 sm:grid-cols-3 gap-2",
                    for mode in [
                        BlossomOptimizationMode::ServerBud05,
                        BlossomOptimizationMode::ClientLocal,
                        BlossomOptimizationMode::RawOriginal,
                    ] {
                        {
                            let selected = prefs.optimization_mode == mode;
                            let next_base = prefs.clone();
                            rsx! {
                                button {
                                    key: "{mode:?}",
                                    r#type: "button",
                                    class: if selected {
                                        "p-3 rounded-xl border-2 border-primary bg-primary/[0.06] text-left transition cursor-pointer"
                                    } else {
                                        "p-3 rounded-xl border border-border bg-background hover:border-primary/40 text-left transition cursor-pointer"
                                    },
                                    onclick: move |_| {
                                        let mut next = next_base.clone();
                                        next.optimization_mode = mode;
                                        spawn(async move {
                                            blossom_store::update_blossom_prefs(next).await;
                                        });
                                    },
                                    div { class: "text-xs font-semibold text-foreground",
                                        "{mode.label()}"
                                    }
                                    p { class: "text-[11px] text-muted-foreground mt-0.5 leading-snug",
                                        "{mode.description()}"
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Auto-mirror backup toggle
            label { class: "flex items-center justify-between gap-4 p-3.5 rounded-xl bg-muted/40 border border-border cursor-pointer",
                div { class: "min-w-0",
                    div { class: "text-sm font-medium text-foreground",
                        "Auto-mirror uploads to backup servers"
                    }
                    p { class: "text-xs text-muted-foreground mt-0.5",
                        "Mirror public media to up to 2 backup servers using BUD-13 / BUD-04 (encrypted DM attachments are never mirrored)."
                    }
                }
                input {
                    r#type: "checkbox",
                    class: "h-4 w-4 rounded border-border accent-primary shrink-0 cursor-pointer",
                    checked: auto_mirror,
                    onchange: move |evt| {
                        let enabled = evt.checked();
                        spawn(async move {
                            settings_store::update_blossom_auto_mirror(enabled).await;
                        });
                    },
                }
            }

            // Reusable Server Manager (priority order, live RTT + BUD capability probes, local cache, publish kind 10063)
            BlossomServerManager {
                compact: true,
                show_publish: true,
                show_local_cache_card: true,
            }
        }
    }
}
