use crate::components::WeatherMetricCard;
use dioxus::prelude::*;
use nostrblue_services_api::weather::units::*;
use crate::stores::weather_settings::WEATHER_SETTINGS;

#[component]
pub fn VisibilityCard(visibility: f64) -> Element {
    let settings = WEATHER_SETTINGS.read();
    let display = meters_to_display(visibility, settings.distance_unit);

    rsx! {
        WeatherMetricCard {
            title: "Visibility",
            icon: rsx! { nostrblue_icons::EyeIcon { class: "w-4 h-4".to_string() } },
                div { class: "text-5xl font-bold text-foreground", "{display}" }
        }
    }
}
