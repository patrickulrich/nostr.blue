use crate::components::weather::WeatherMetricCard;
use dioxus::prelude::*;
use crate::services::weather::units::*;
use crate::stores::weather::weather_settings::WEATHER_SETTINGS;

#[component]
pub fn VisibilityCard(visibility: f64) -> Element {
    let settings = WEATHER_SETTINGS.read();
    let display = meters_to_display(visibility, settings.distance_unit);

    rsx! {
        WeatherMetricCard {
            title: "Visibility",
            icon: rsx! { crate::components::icons::EyeIcon { class: "w-4 h-4".to_string() } },
                div { class: "text-5xl font-bold text-foreground", "{display}" }
        }
    }
}
