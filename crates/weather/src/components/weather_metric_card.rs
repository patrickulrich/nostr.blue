//! One tactile Bento card of the weather dashboard.

use dioxus::prelude::*;

/// A Bento metric card: compact uppercase title + icon, expressive central
/// reading, optional atmospheric backdrop, and optional footer metadata.
#[component]
pub fn WeatherMetricCard(
    title: &'static str,
    icon: Element,
    children: Element,
    #[props(default)] backdrop: Option<Element>,
    #[props(default)] footer: Option<Element>,
) -> Element {
    let over_backdrop = if backdrop.is_some() {
        " relative z-10"
    } else {
        ""
    };
    rsx! {
        div { class: "bg-card border border-border rounded-2xl p-4 min-h-[172px] flex flex-col justify-between overflow-hidden relative shadow-xs",
            if let Some(backdrop) = backdrop {
                div { class: "absolute inset-0 pointer-events-none", {backdrop} }
            }
            div { class: "flex items-center gap-1.5 text-xs font-semibold uppercase tracking-wide text-muted-foreground{over_backdrop}",
                {icon}
                span { class: "truncate", "{title}" }
            }
            div { class: "flex-1 flex flex-col items-center justify-center min-h-0 py-2{over_backdrop}",
                {children}
            }
            if let Some(footer) = footer {
                div { class: "{over_backdrop}", {footer} }
            }
        }
    }
}
