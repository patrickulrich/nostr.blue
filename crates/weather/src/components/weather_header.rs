use dioxus::prelude::*;
use nostrblue_services_api::weather::types::*;
use nostrblue_services_api::weather::units::*;

use crate::components::weather_illustrations::{hero_gradient_classes, WeatherIllustration};
use crate::stores::weather_settings::WEATHER_SETTINGS;

#[component]
pub fn WeatherHeader(
    current: CurrentWeather,
    today: Option<DailyForecast>,
    #[props(default)] summary: Option<String>,
    #[props(default)] local_clock: Option<String>,
) -> Element {
    let settings = WEATHER_SETTINGS.read();
    let gradient = hero_gradient_classes(current.weather_code, current.is_day);
    let temp = format_temperature_brief(current.temperature, settings.temperature_unit);
    let unit_suffix = match settings.temperature_unit {
        TemperatureUnit::Celsius => "C",
        TemperatureUnit::Fahrenheit => "F",
    };
    let feels = format_temperature_brief(current.feels_like, settings.temperature_unit);
    let high = today
        .as_ref()
        .map(|t| format_temperature_brief(t.temperature_max, settings.temperature_unit));
    let low = today
        .as_ref()
        .map(|t| format_temperature_brief(t.temperature_min, settings.temperature_unit));

    rsx! {
        div { class: "relative overflow-hidden bg-gradient-to-br {gradient} rounded-3xl p-6 sm:p-7 text-white shadow-lg transition-all duration-700",
            // Subtle atmospheric radial light accent
            div {
                class: "pointer-events-none absolute -top-12 -right-12 w-56 h-56 rounded-full bg-white/10 blur-2xl",
            }
            div { class: "relative z-10 flex items-start justify-between gap-4",
                div { class: "min-w-0",
                    div { class: "flex items-center gap-2 text-xs font-medium tracking-wide uppercase text-white/80",
                        span { "{current.weather_code.description()}" }
                        if let Some(clock) = local_clock {
                            span { class: "opacity-60", "·" }
                            span { class: "tabular-nums", "{clock}" }
                        }
                    }
                    div { class: "mt-2 flex items-baseline gap-1",
                        span { class: "nb-font-editorial text-7xl sm:text-8xl font-bold tracking-tight tabular-nums leading-none",
                            "{temp}"
                        }
                        span { class: "text-xl sm:text-2xl font-medium text-white/75", "{unit_suffix}" }
                    }
                    div { class: "mt-3 flex flex-wrap items-center gap-x-3 gap-y-1 text-sm text-white/90",
                        span { class: "tabular-nums", "Feels like {feels}" }
                        if let (Some(h), Some(l)) = (high, low) {
                            span { class: "opacity-50", "·" }
                            span { class: "tabular-nums font-medium", "High {h}" }
                            span { class: "tabular-nums text-white/80", "Low {l}" }
                        }
                    }
                }
                WeatherIllustration {
                    code: current.weather_code,
                    is_day: current.is_day,
                    size: 96,
                }
            }
            if let Some(summary_text) = summary {
                div { class: "relative z-10 mt-5 pt-3.5 border-t border-white/15 flex items-center gap-2 text-sm text-white/95",
                    nostrblue_icons::SparklesIcon { class: "w-4 h-4 shrink-0 text-white/80".to_string() }
                    p { class: "leading-snug", "{summary_text}" }
                }
            }
        }
    }
}
