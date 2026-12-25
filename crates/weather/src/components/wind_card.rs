use dioxus::prelude::*;
use nostrblue_services_api::weather::units::*;

use crate::components::charts::WindCompass;
use crate::components::WeatherMetricCard;
use crate::stores::weather_settings::WEATHER_SETTINGS;

#[component]
pub fn WindCard(speed: f64, direction: i32, gusts: f64) -> Element {
    let settings = WEATHER_SETTINGS.read();
    let gusts_str = format_wind_speed(gusts, settings.wind_speed_unit);
    let dir_label = wind_direction_label(direction);
    let bft = ms_to_beaufort(speed);
    let bft_desc = beaufort_description(bft);
    let unit_short = match settings.wind_speed_unit {
        WindSpeedUnit::Ms => "m/s",
        WindSpeedUnit::Kmh => "km/h",
        WindSpeedUnit::Mph => "mph",
        WindSpeedUnit::Knots => "kn",
    };

    rsx! {
        WeatherMetricCard {
            title: "Wind",
            icon: rsx! { nostrblue_icons::WindIcon { class: "w-4 h-4".to_string() } },
            footer: rsx! {
                div { class: "flex flex-wrap items-center justify-between gap-1 text-xs text-muted-foreground pt-2 border-t border-border/60",
                    span { class: "font-medium text-foreground", "{dir_label} · {bft_desc}" }
                    if gusts > speed + 1.0 {
                        span { class: "tabular-nums", "Gusts {gusts_str}" }
                    }
                }
            },
            div { class: "w-24 h-24",
                WindCompass {
                    direction: direction as f64,
                    speed: match settings.wind_speed_unit {
                        WindSpeedUnit::Ms => speed,
                        WindSpeedUnit::Kmh => ms_to_kmh(speed),
                        WindSpeedUnit::Mph => ms_to_mph(speed),
                        WindSpeedUnit::Knots => ms_to_knots(speed),
                    },
                    speed_unit_label: unit_short.to_string(),
                    size: 100.0,
                }
            }
        }
    }
}
