use crate::components::weather::WeatherMetricCard;
use dioxus::prelude::*;
use crate::services::weather::units::*;
use crate::stores::weather::weather_settings::WEATHER_SETTINGS;
use crate::components::weather::charts::WaterFill;

#[component]
pub fn HumidityCard(humidity: i32, dew_point: f64) -> Element {
    let settings = WEATHER_SETTINGS.read();
    let dp_brief = format_temperature_brief(dew_point, settings.temperature_unit);

    rsx! {
        WeatherMetricCard {
            title: "Humidity",
            icon: rsx! { crate::components::icons::DropletIcon { class: "w-4 h-4".to_string() } },
            backdrop: rsx! {
                WaterFill {
                    percent: humidity as f64,
                    width: 200.0,
                    height: 200.0,
                }
            },
            footer: rsx! {
                div { class: "absolute bottom-2 left-2 z-10 bg-background/70 backdrop-blur-sm rounded-full px-2.5 py-1 text-xs font-medium text-foreground",
                    "{dp_brief} Dew point"
                }
            },
            div { class: "text-5xl font-bold text-foreground", "{humidity}%" }
        }
    }
}