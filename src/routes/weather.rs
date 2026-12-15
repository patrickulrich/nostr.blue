use crate::routes::Route;
use dioxus::prelude::*;

pub use nostrblue_weather::views::{WeatherDetail, WeatherHome};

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
