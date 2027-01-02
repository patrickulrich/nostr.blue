use crate::components::icons::{EyeIcon, EyeOffIcon};
use crate::stores::ui::settings_store::{self, AppSettingsStoreExt};
use dioxus::prelude::*;

#[derive(Props, Clone, PartialEq)]
pub struct SensitiveContentProps {
    pub reason: Option<String>,
    pub children: Element,
    /// Controlled reveal state. When `Some`, the component reads and writes
    /// that signal instead of its own, so a caller can drive other behavior
    /// (playback, watched state) off the same flag. With neither prop,
    /// behavior is unchanged.
    #[props(default)]
    pub revealed: Option<Signal<bool>>,
    /// Called on every reveal change, controlled or not.
    #[props(default)]
    pub on_change: Option<EventHandler<bool>>,
}

#[component]
pub fn SensitiveContent(props: SensitiveContentProps) -> Element {
    let internal = use_signal(|| false);
    let policy = {
        let store = settings_store::SETTINGS.resolve();
        let explicit = *store.sensitive_content_policy().read();
        let legacy_show = *store.show_sensitive_content().read();
        explicit.unwrap_or(if legacy_show {
            settings_store::SensitiveContentPolicy::Show
        } else {
            settings_store::SensitiveContentPolicy::Blur
        })
    };

    if policy == settings_store::SensitiveContentPolicy::Show {
        return rsx! { {props.children} };
    }

    // The caller's signal when controlled, else our own. Reading it here
    // subscribes this component to external changes too.
    let revealed: Signal<bool> = props.revealed.unwrap_or(internal);
    let is_revealed = *revealed.read();
    let on_change = props.on_change;
    // `Copy` and `Fn`: writes through a fresh copy of the (Copy) signal
    // handle, so every reveal control can own one.
    let set_revealed = move |value: bool| {
        let mut signal = revealed;
        signal.set(value);
        if let Some(handler) = on_change {
            handler.call(value);
        }
    };

    if policy == settings_store::SensitiveContentPolicy::Hide && !is_revealed {
        return rsx! {
            div { class: "flex items-center justify-between gap-2 px-3 py-2 rounded-xl bg-muted/60 border border-border/70 text-xs text-muted-foreground",
                div { class: "flex items-center gap-2 min-w-0",
                    EyeOffIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                    span { class: "truncate",
                        if let Some(ref reason) = props.reason {
                            "Hidden sensitive content · {reason}"
                        } else {
                            "Hidden sensitive content"
                        }
                    }
                }
                button {
                    r#type: "button",
                    class: "text-xs font-medium text-primary hover:underline shrink-0 cursor-pointer",
                    onclick: move |evt| {
                        evt.stop_propagation();
                        set_revealed(true);
                    },
                    "Reveal"
                }
            }
        };
    }

    rsx! {
        div { class: "relative overflow-hidden rounded-lg",
            if is_revealed {
                div { class: "transition-opacity duration-200",
                    {props.children}
                }
                button {
                    class: "absolute bottom-1 right-1 text-xs text-muted-foreground hover:text-foreground px-2 py-0.5 bg-background/80 rounded z-10",
                    onclick: move |evt| {
                        evt.stop_propagation();
                        set_revealed(false);
                    },
                    EyeIcon { class: "w-3 h-3 inline".to_string() }
                    " Hide"
                }
            } else {
                // Defer mounting children until revealed so blurred images/videos
                // never fire third-party network requests before user consent.
                div {
                    class: "min-h-[120px] w-full bg-muted/80 backdrop-blur-md border border-border rounded-lg p-6 flex flex-col items-center justify-center gap-2 cursor-pointer hover:bg-muted transition",
                    role: "button",
                    tabindex: "0",
                    onclick: move |evt| {
                        evt.stop_propagation();
                        set_revealed(true);
                    },
                    onkeydown: move |evt: KeyboardEvent| {
                        if matches!(evt.key(), Key::Enter)
                            || matches!(evt.key(), Key::Character(ref ch) if ch == " ")
                        {
                            evt.prevent_default();
                            evt.stop_propagation();
                            set_revealed(true);
                        }
                    },
                    EyeOffIcon { class: "w-6 h-6 text-muted-foreground".to_string() }
                    p { class: "text-foreground text-sm font-medium text-center",
                        if let Some(ref reason) = props.reason {
                            "{reason}"
                        } else {
                            "Sensitive Content"
                        }
                    }
                    span { class: "text-muted-foreground text-xs", "Click to reveal" }
                }
            }
        }
    }
}
