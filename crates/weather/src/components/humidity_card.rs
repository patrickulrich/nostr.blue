use dioxus::prelude::*;
use nostrblue_services_api::weather::units::*;

use crate::components::charts::WaterFill;
use crate::components::WeatherMetricCard;
use crate::stores::weather_settings::WEATHER_SETTINGS;

#[component]
pub fn HumidityCard(humidity: i32, dew_point: f64) -> Element {
    let settings = WEATHER_SETTINGS.read();
    let dp_brief = format_temperature_brief(dew_point, settings.temperature_unit);
    let comfort = humidity_description(humidity);

    rsx! {
        WeatherMetricCard {
            title: "Humidity",
            icon: rsx! { nostrblue_icons::DropletIcon { class: "w-4 h-4".to_string() } },
            backdrop: rsx! {
                WaterFill {
                    percent: humidity as f64,
                    width: 200.0,
                    height: 200.0,
                }
            },
            footer: rsx! {
                div { class: "flex items-center justify-between gap-2 text-xs pt-2 border-t border-border/50",
                    span { class: "font-medium text-foreground", "{comfort}" }
                    span { class: "px-2 py-0.5 rounded-full bg-background/75 backdrop-blur-xs text-foreground font-medium tabular-nums",
                        "Dew {dp_brief}"
                    }
                }
            },
            div { class: "text-4xl font-bold text-foreground tabular-nums", "{humidity}%" }
        }
    }
}
