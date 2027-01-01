//! Step 6 of `/welcome`: Interactive `+` Fold-Out Tour & Customization Guide.

use dioxus::prelude::*;

use crate::components::icons::{ArrowLeftIcon, SettingsIcon, SparklesIcon};
use crate::routes::Route;
use crate::stores::ui::i18n::tr;

use super::state::WelcomeStep;

/// Step 6: Interactive `+` create launcher showcase and final entry into the app.
#[component]
pub(super) fn WelcomeControlsTourStep(mut step: Signal<WelcomeStep>) -> Element {
    let navigator = use_navigator();

    rsx! {
        div { class: "rounded-2xl border border-border bg-card p-6 space-y-5",
            div { class: "text-center space-y-1",
                h2 { class: "text-lg font-bold",
                    "One "
                    span { class: "text-blue-500", "+" }
                    " Button to Create Anything"
                }
                p { class: "text-xs text-muted-foreground max-w-md mx-auto",
                    "Your post menu folds out from the blue + button anywhere in nostr.blue. Try tapping + or switching sections below."
                }
            }

            crate::components::WelcomeCreateFoldoutDemo {}

            div { class: "grid grid-cols-1 sm:grid-cols-3 gap-3",
                div { class: "p-3.5 rounded-xl bg-background border border-border space-y-1.5",
                    div { class: "text-xs font-bold text-blue-500",
                        "+ Quick Double Arc"
                    }
                    p { class: "text-xs text-muted-foreground leading-relaxed",
                        "Tap + from the bottom bar or sidebar to fan out Note, Photo, Story, Vert, Voice, and Poll in one quick motion."
                    }
                }
                div { class: "p-3.5 rounded-xl bg-background border border-border space-y-1.5",
                    div { class: "inline-flex items-center gap-1 text-xs font-bold text-blue-500",
                        SparklesIcon { class: "w-3.5 h-3.5".to_string() }
                        "Smart Center & {tr(\"nav.more\")}"
                    }
                    p { class: "text-xs text-muted-foreground leading-relaxed",
                        "The center orb adapts to whichever app you are browsing (like Sites, Games, or Recipes). Tap More for all creators."
                    }
                }
                div { class: "p-3.5 rounded-xl bg-background border border-border space-y-1.5",
                    div { class: "inline-flex items-center gap-1 text-xs font-bold text-blue-500",
                        SettingsIcon { class: "w-3.5 h-3.5".to_string() }
                        "Edit Anytime in Settings"
                    }
                    p { class: "text-xs text-muted-foreground leading-relaxed",
                        "Personalize your + menu, Fast Pass shortcuts, pinned NIP-5A/5D sites, and sidebar anytime — synced encrypted via NIP-78."
                    }
                }
            }

            div { class: "flex flex-wrap items-center justify-between gap-3 pt-2 border-t border-border",
                div { class: "flex items-center gap-2",
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1 px-3 py-2 text-xs rounded-xl border border-border text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                        onclick: move |_| step.set(WelcomeStep::FeatureHubs),
                        ArrowLeftIcon { class: "w-3.5 h-3.5".to_string() }
                        "{tr(\"common.back\")}"
                    }
                    button {
                        r#type: "button",
                        class: "px-3.5 py-2 text-xs font-medium rounded-xl border border-border hover:bg-accent text-foreground transition cursor-pointer",
                        onclick: move |_| {
                            *crate::stores::back_navigation::CREATE_MENU_CUSTOMIZER_OPEN.write() = true;
                        },
                        "Customize my + menu now"
                    }
                }
                button {
                    r#type: "button",
                    "data-testid": "welcome-finish-btn",
                    title: "{tr(\"common.done\")}",
                    class: "px-6 py-2.5 text-sm font-semibold rounded-xl bg-gradient-to-br from-blue-500 to-blue-600 hover:from-blue-600 hover:to-blue-700 text-white shadow-md shadow-blue-500/30 transition cursor-pointer",
                    onclick: move |_| {
                        navigator.push(Route::Home { list: String::new() });
                    },
                    "Enter nostr.blue →"
                }
            }
        }
    }
}
