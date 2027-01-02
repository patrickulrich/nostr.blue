use dioxus::prelude::*;
use nostrblue_services_api::weather::units::*;

use crate::components::WeatherMetricCard;
use crate::stores::weather_settings::WEATHER_SETTINGS;

#[component]
pub fn PrecipitationCard(sum: f64, probability: i32, rain: f64, snow: f64) -> Element {
    let settings = WEATHER_SETTINGS.read();
    let total = format_precipitation(sum, settings.precipitation_unit);

    rsx! {
        WeatherMetricCard {
            title: "Precipitation",
            icon: rsx! { nostrblue_icons::DropletIcon { class: "w-4 h-4".to_string() } },
            footer: rsx! {
                div { class: "pt-2 border-t border-border/60 text-xs text-muted-foreground space-y-0.5",
                    div { class: "flex items-center justify-between",
                        span { "Today's chance" }
                        span { class: "font-semibold text-sky-600 dark:text-sky-400 tabular-nums", "{probability}%" }
                    }
                    if rain > 0.1 {
                        {
                            let rain_str = format_precipitation(rain, settings.precipitation_unit);
                            rsx! {
                                div { class: "flex items-center justify-between text-[11px]",
                                    span { "Rain" }
                                    span { class: "tabular-nums", "{rain_str}" }
                                }
                            }
                        }
                    }
                    if snow > 0.1 {
                        {
                            let snow_str = format_precipitation(snow, settings.precipitation_unit);
                            rsx! {
                                div { class: "flex items-center justify-between text-[11px]",
                                    span { "Snowfall" }
                                    span { class: "tabular-nums", "{snow_str}" }
                                }
                            }
                        }
                    }
                }
            },
            div { class: "text-center",
                div { class: "text-3xl sm:text-4xl font-bold text-foreground tabular-nums", "{total}" }
                div { class: "text-xs text-muted-foreground mt-1", "Expected today" }
            }
        }
    }
}
