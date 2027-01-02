use dioxus::prelude::*;
use nostrblue_services_api::weather::units::*;

use crate::components::WeatherMetricCard;

fn uv_guidance(level: UvLevel) -> &'static str {
    match level {
        UvLevel::Low => "Minimal sun protection needed",
        UvLevel::Moderate => "Wear sunglasses & SPF 30+ midday",
        UvLevel::High => "Apply SPF 30+ and seek shade 11–3",
        UvLevel::VeryHigh => "Extra protection; avoid direct noon sun",
        UvLevel::Extreme => "Avoid direct sun; full SPF & hat advised",
    }
}

#[component]
pub fn UvCard(
    uv_index: f64,
    #[props(default)] peak_uv: Option<(f64, String)>,
) -> Element {
    let level = UvLevel::from_index(uv_index);
    let guidance = uv_guidance(level);
    let dot_colors = ["#22c55e", "#eab308", "#f97316", "#ef4444", "#a855f7"];
    let active_dots = match level {
        UvLevel::Low => 1,
        UvLevel::Moderate => 2,
        UvLevel::High => 3,
        UvLevel::VeryHigh => 4,
        UvLevel::Extreme => 5,
    };

    rsx! {
        WeatherMetricCard {
            title: "UV index",
            icon: rsx! { nostrblue_icons::SunIcon { class: "w-4 h-4".to_string() } },
            footer: rsx! {
                div { class: "pt-2 border-t border-border/60 space-y-0.5 text-xs",
                    div { class: "text-muted-foreground leading-snug", "{guidance}" }
                    if let Some((peak, ref when)) = peak_uv {
                        if peak > uv_index + 0.5 {
                            div { class: "text-[11px] font-medium text-foreground tabular-nums",
                                "Peak {peak:.0} around {when}"
                            }
                        }
                    }
                }
            },
            div { class: "flex flex-col items-center",
                div { class: "flex items-baseline gap-2",
                    span { class: "text-4xl font-bold text-foreground tabular-nums", "{uv_index:.1}" }
                    span { class: "text-sm font-medium text-muted-foreground", "{level.label()}" }
                }
                div { class: "flex items-center gap-1.5 mt-3",
                    for (i, color) in dot_colors.iter().enumerate() {
                        {
                            let active = (i + 1) <= active_dots;
                            let opacity = if active { "1" } else { "0.22" };
                            rsx! {
                                div {
                                    key: "{i}",
                                    class: "w-5 h-2 rounded-full transition-opacity",
                                    style: "background-color: {color}; opacity: {opacity};",
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
