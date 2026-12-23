use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::Route;
use crate::stores::{
    map_store::MapLayer,
    settings_store::{AppSettingsStoreExt, SETTINGS},
};
use dioxus::prelude::*;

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
    let on_select_day = use_callback(move |date: String| {
        nav.push(Route::WeatherDetail { date });
    });
    #[cfg(feature = "ai_chat")]
    let on_ask_ai = Some(use_callback(
        move |(city, excerpt, system_context): (String, String, String)| {
            crate::stores::ai_chat_seed_store::open_quick_ai(
                crate::stores::ai_chat_seed_store::AiContextPayload {
                    kind: crate::stores::ai_chat_seed_store::AiContextKind::Weather,
                    title: format!("Weather in {city}"),
                    subtitle: Some("Live Open-Meteo Forecast".to_string()),
                    excerpt,
                    system_context,
                    source_route: Some(Route::WeatherHome {}),
                    suggested_prompts: vec![
                        crate::stores::ai_chat_seed_store::AiQuickPrompt::new(
                            "What to wear",
                            "Based on this forecast, what should I wear and bring today?",
                        ),
                        crate::stores::ai_chat_seed_store::AiQuickPrompt::new(
                            "Outdoor plans",
                            "What are the best windows for outdoor activities over the next 24–48 hours?",
                        ),
                        crate::stores::ai_chat_seed_store::AiQuickPrompt::new(
                            "Weather & air risks",
                            "Highlight any rain, wind, UV, or air quality precautions I should watch for.",
                        ),
                    ],
                    auto_prompt: None,
                },
            );
        },
    ));
    #[cfg(not(feature = "ai_chat"))]
    let on_ask_ai: Option<EventHandler<(String, String, String)>> = None;
    rsx! {
        nostrblue_weather::WeatherHome {
            radar,
            mobile_menu_trigger: Some(rsx! { MobileMenuAvatarTrigger {} }),
            on_select_day: Some(on_select_day),
            on_ask_ai,
        }
    }
}

#[component]
pub fn WeatherDetail(date: String) -> Element {
    let nav = navigator();
    let on_back = use_callback(move |_: ()| {
        if nav.can_go_back() {
            nav.go_back();
        } else {
            let _ = nav.replace(Route::WeatherHome {});
        }
    });
    let on_select_day = use_callback(move |next_date: String| {
        let _ = nav.replace(Route::WeatherDetail { date: next_date });
    });
    rsx! {
        nostrblue_weather::WeatherDetail {
            date,
            on_back: Some(on_back),
            on_select_day: Some(on_select_day),
        }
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
