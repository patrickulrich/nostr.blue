use crate::routes::Route;
use dioxus::prelude::*;

use crate::stores::{
    map_store::MapLayer,
    settings_store::{AppSettingsStoreExt, SETTINGS},
};
pub use nostrblue_weather::views::WeatherDetail;
#[component]
pub fn WeatherHome() -> Element {
    let prefs = SETTINGS.resolve().maps().read().clone();
    let nav = navigator();
    let radar = nostrblue_weather::components::weather_radar::RadarSettings {
        style: prefs.basemap,
        dark: crate::stores::theme_store::is_dark_mode(),
        server: prefs.radar_url,
        expand: use_callback(move |p| {
            let mut query = crate::routes::MapQuery::layers(vec![MapLayer::Radar]);
            query.0.point = Some(p);
            query.0.z = Some(7);
            nav.push(Route::Maps { query });
        }),
    };
    rsx! {
        nostrblue_weather::WeatherHome { radar }
    }
}

#[component]
pub fn WeatherSearch() -> Element {
    let nav = navigator();
    rsx! {
        nostrblue_weather::views::WeatherSearchView {
            on_navigate_home: move |_| {
                nav.push(Route::WeatherHome {});
            },
        }
    }
}
