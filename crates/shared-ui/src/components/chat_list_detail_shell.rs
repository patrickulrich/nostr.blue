//! Shared responsive list-detail messaging shell (`ChatListDetailShell`)
//! powering both `/dms` (unified multi-protocol hub) and `/marmot` (standalone
//! Marmot MLS workspace).
//!
//! Layout contract:
//! - `< md`: single-pane list OR detail view (controlled by `has_selection`),
//!   preserving list scroll offset when returning from a thread.
//! - `md:`+: two-pane master-detail split (`w-[340px] lg:w-[380px]` list column
//!   + `flex-1 min-w-0` detail canvas) inside `h-dynamic-screen flex flex-col
//!   overflow-hidden bg-background`.
//! - **Guaranteed Dioxus 0.7.10 Scope Remount**: wraps the active detail pane
//!   inside a 1-element keyed fragment (`for active_key in [detail_key]`) so
//!   switching rooms tears down the previous room's `ScopeId`, runs `use_drop`,
//!   and eliminates stale `use_signal` bleed across conversations.

use dioxus::prelude::*;

/// Responsive master-detail messaging shell shared across `/dms` and `/marmot`.
#[component]
pub fn ChatListDetailShell(
    /// Whether a conversation is currently selected (controls `< md` pane visibility).
    has_selection: bool,
    /// Stable room key driving the 1-element keyed fragment around `detail_pane`.
    /// When `None`, `empty_detail` is rendered on `md:`+ viewports.
    detail_key: Option<String>,
    /// Optional top frosted shell header rendered above the split body.
    #[props(default)]
    header: Option<Element>,
    /// Optional banner rendered between the header and the split panes (e.g. offline/sync).
    #[props(default)]
    banner: Option<Element>,
    /// Left master list column (`w-full md:w-[340px] lg:w-[380px]`).
    list_pane: Element,
    /// Right active conversation detail pane (remounted on every `detail_key` change).
    detail_pane: Element,
    /// Placeholder rendered on `md:`+ viewports when `detail_key` is `None`.
    #[props(default)]
    empty_detail: Option<Element>,
) -> Element {
    let list_pane_class = if has_selection {
        "hidden md:flex md:flex-col md:w-[340px] lg:w-[380px] shrink-0 border-r border-border bg-background min-h-0 overflow-hidden"
    } else {
        "flex flex-col w-full md:w-[340px] lg:w-[380px] shrink-0 md:border-r border-border bg-background min-h-0 overflow-hidden"
    };

    let detail_pane_class = if has_selection {
        "flex flex-col flex-1 min-w-0 min-h-0 bg-background overflow-hidden"
    } else {
        "hidden md:flex md:flex-col flex-1 min-w-0 min-h-0 bg-background overflow-hidden"
    };

    rsx! {
        div { class: "h-dynamic-screen flex flex-col overflow-hidden bg-background text-foreground",
            if let Some(hdr) = header {
                div { class: "shrink-0", {hdr} }
            }
            if let Some(bnr) = banner {
                div { class: "shrink-0", {bnr} }
            }
            div { class: "flex flex-1 min-h-0 overflow-hidden",
                aside { class: "{list_pane_class}",
                    {list_pane}
                }
                section { class: "{detail_pane_class}",
                    if let Some(active_key) = detail_key {
                        // 1-element keyed fragment guarantees Dioxus `diff_keyed_children`
                        // executes full scope teardown & fresh hook init on room switch.
                        for (k, pane) in std::iter::once((active_key, detail_pane)) {
                            div {
                                key: "{k}",
                                class: "flex flex-col flex-1 min-h-0 min-w-0 overflow-hidden",
                                {pane}
                            }
                        }
                    } else if let Some(empty) = empty_detail {
                        div { class: "flex flex-col flex-1 min-h-0 items-center justify-center p-6",
                            {empty}
                        }
                    }
                }
            }
        }
    }
}
