use dioxus::prelude::*;
use nostrblue_services_api::weather::units::*;

use crate::components::WeatherMetricCard;
use crate::stores::weather_settings::WEATHER_SETTINGS;

#[component]
pub fn VisibilityCard(
    visibility: f64,
    #[props(default)] cloud_cover: Option<i32>,
) -> Element {
    let settings = WEATHER_SETTINGS.read();
    let display = meters_to_display(visibility, settings.distance_unit);
    let desc = visibility_description(visibility);

    rsx! {
        WeatherMetricCard {
            title: "Visibility",
            icon: rsx! { nostrblue_icons::EyeIcon { class: "w-4 h-4".to_string() } },
            footer: rsx! {
                div { class: "flex items-center justify-between gap-2 text-xs text-muted-foreground pt-2 border-t border-border/60",
                    span { class: "truncate", "{desc}" }
                    if let Some(clouds) = cloud_cover {
                        span { class: "inline-flex items-center gap-1 shrink-0 tabular-nums font-medium text-foreground",
                            nostrblue_icons::CloudIcon { class: "w-3.5 h-3.5 text-muted-foreground".to_string() }
                            "{clouds}%"
                        }
                    }
                }
            },
            div { class: "text-4xl font-bold text-foreground tabular-nums", "{display}" }
        }
    }
}
