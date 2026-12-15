use crate::components::WeatherMetricCard;
use dioxus::prelude::*;
use nostrblue_services_api::weather::types::HourlyForecast;
use nostrblue_services_api::weather::units::*;
use crate::components::charts::AqiGradientBar;

#[component]
pub fn AirQualityCard(hourly: Vec<HourlyForecast>) -> Element {
    let current = hourly.first();
    let (pm25, pm10, no2, o3, so2, co) = match current {
        Some(h) => (
            h.pm2_5.unwrap_or(0.0),
            h.pm10.unwrap_or(0.0),
            h.nitrogen_dioxide.unwrap_or(0.0),
            h.ozone.unwrap_or(0.0),
            h.sulphur_dioxide.unwrap_or(0.0),
            h.carbon_monoxide.unwrap_or(0.0),
        ),
        None => (0.0, 0.0, 0.0, 0.0, 0.0, 0.0),
    };

    let aqi = calculate_aqi(pm25, pm10, no2, o3, so2, co);
    let level = AqiLevel::from_aqi(aqi);

    rsx! {
        WeatherMetricCard {
            title: "Air quality",
            icon: rsx! { nostrblue_icons::WindIcon { class: "w-4 h-4".to_string() } },
                div { class: "text-5xl font-bold text-foreground", "{aqi:.0}" }
                div { class: "w-full max-w-[100px] mt-3",
                    AqiGradientBar {
                        aqi: aqi,
                        max: 500.0,
                        width: 100.0,
                    }
                }
                div { class: "text-sm text-muted-foreground mt-2", "{level.label()}" }
        }
    }
}
