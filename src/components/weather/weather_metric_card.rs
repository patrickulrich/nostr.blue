//! One square of the weather dashboard.

use dioxus::prelude::*;

/// A square of the dashboard: its title under an icon, the reading, and
/// what else the square says about it. A `backdrop` is a drawing of the
/// same measurement behind them, filling the square.
#[component]
pub fn WeatherMetricCard(
    title: &'static str,
    icon: Element,
    children: Element,
    #[props(default)]
    backdrop: Option<Element>,
    #[props(default)]
    footer: Option<Element>,
) -> Element {
    let over_backdrop = if backdrop.is_some() { " relative z-10" } else { "" };
    rsx! {
        div { class: "bg-card border border-border rounded-2xl p-3 aspect-square flex flex-col overflow-hidden relative",
            if let Some(backdrop) = backdrop {
                div { class: "absolute inset-0 pointer-events-none", {backdrop} }
            }
            div { class: "flex items-center justify-center gap-1.5 text-sm font-medium text-foreground{over_backdrop}",
                {icon}
                span { class: "truncate", "{title}" }
            }
            div { class: "flex-1 flex flex-col items-center justify-center min-h-0{over_backdrop}",
                {children}
            }
            if let Some(footer) = footer {
                {footer}
            }
        }
    }
}
