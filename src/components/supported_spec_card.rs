use crate::routes::Route;
use crate::utils::nips_registry::registry::{SpecType, SupportedSpec};
use dioxus::prelude::*;

fn family_badge_class(spec_type: SpecType) -> &'static str {
    match spec_type {
        SpecType::Nip => "bg-primary/12 text-primary border-primary/25",
        SpecType::Nbip => "bg-blue-500/12 text-blue-700 dark:text-blue-300 border-blue-500/30",
        SpecType::Community => {
            "bg-violet-500/12 text-violet-700 dark:text-violet-300 border-violet-500/30"
        }
        SpecType::Nut => {
            "bg-emerald-500/12 text-emerald-700 dark:text-emerald-300 border-emerald-500/30"
        }
        SpecType::Bud => "bg-pink-500/12 text-pink-700 dark:text-pink-300 border-pink-500/30",
        SpecType::Nkbip => "bg-amber-500/12 text-amber-700 dark:text-amber-300 border-amber-500/30",
        SpecType::Dip => "bg-cyan-500/12 text-cyan-700 dark:text-cyan-300 border-cyan-500/30",
        SpecType::Market => "bg-orange-500/12 text-orange-700 dark:text-orange-300 border-orange-500/30",
    }
}

/// Card for a single supported protocol spec on the "Our Specs" grid.
#[component]
pub fn SupportedSpecCard(spec: SupportedSpec) -> Element {
    let route_id = spec.route_id();
    let badge = spec.badge();
    let title = spec.title;
    let badge_cls = family_badge_class(spec.spec_type);
    let is_legacy = spec.is_legacy();
    let is_draft = spec.is_draft();
    let is_live_on_nostr = spec.live_naddr().is_some();

    let kind_chips: Vec<&str> = spec
        .kinds
        .map(|k| k.split(',').map(str::trim).filter(|s| !s.is_empty()).collect())
        .unwrap_or_default();
    let visible_kinds: Vec<&str> = kind_chips.iter().copied().take(3).collect();
    let extra_kinds = kind_chips.len().saturating_sub(3);

    // Live community NIPs (naddr-backed) open via AddressViewer; bundled specs at /nips/.
    let target = if spec.naddr.is_some() {
        Route::AddressViewer { address: route_id }
    } else {
        Route::NipDetail { nip_id: route_id }
    };

    rsx! {
        Link {
            to: target,
            class: "block group h-full",
            div { class: "rounded-2xl bg-card border border-border/60 shadow-xs p-4 hover:border-primary/40 hover:shadow-md transition-all duration-200 h-full flex flex-col gap-2.5",
                div { class: "flex items-center justify-between gap-2 flex-wrap",
                    span { class: "inline-flex items-center px-2.5 py-0.5 rounded-full text-xs font-mono font-semibold border shrink-0 {badge_cls}",
                        "{badge}"
                    }
                    div { class: "flex items-center gap-1.5 flex-wrap",
                        if is_legacy {
                            span { class: "inline-flex items-center px-2 py-0.5 rounded-full text-[11px] font-medium bg-amber-500/12 text-amber-700 dark:text-amber-300 border border-amber-500/25",
                                "Legacy"
                            }
                        }
                        if is_draft {
                            span { class: "inline-flex items-center px-2 py-0.5 rounded-full text-[11px] font-medium bg-sky-500/12 text-sky-700 dark:text-sky-300 border border-sky-500/25",
                                "Draft"
                            }
                        }
                        if is_live_on_nostr {
                            span { class: "inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-medium bg-emerald-500/10 text-emerald-700 dark:text-emerald-300 border border-emerald-500/25",
                                span { class: "w-1.5 h-1.5 rounded-full bg-emerald-500 shrink-0" }
                                "Live on Nostr"
                            }
                        }
                    }
                }
                h3 { class: "text-[15px] font-semibold text-foreground group-hover:text-primary transition-colors line-clamp-2 leading-snug",
                    "{title}"
                }
                if !visible_kinds.is_empty() {
                    div { class: "mt-auto pt-1 flex flex-wrap items-center gap-1",
                        for k in visible_kinds {
                            span {
                                key: "{k}",
                                class: "px-1.5 py-0.5 rounded-md bg-muted/70 text-muted-foreground font-mono text-[11px] leading-none",
                                "{k}"
                            }
                        }
                        if extra_kinds > 0 {
                            span { class: "text-[11px] text-muted-foreground font-mono pl-0.5",
                                "+{extra_kinds}"
                            }
                        }
                    }
                }
            }
        }
    }
}
