//! Universal frosted `ComposerShell` for `/new` and `/create` composer pages.
//!
//! Zero-`Route` edition in `nostrblue-shared-ui`: takes `Option<NavigationTarget>`
//! for `back_route` and optional `action_icon` + `action_accent` so every vertical
//! crate can share the exact same frosted composer chrome without depending upward
//! on root `Route` or `CreateAction`.

use crate::components::icons::{
    AlertTriangleIcon, ArrowLeftIcon, CheckIcon, LockIcon, SpinnerIcon, XIcon,
};
use crate::components::{ClientInitializing, ConfirmModal};
use crate::route_paths;
use crate::stores::auth_store;
use crate::stores::nostr_client::{self, HAS_SIGNER};
use dioxus::prelude::*;

/// Maximum content width preset for a composer studio.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ComposerWidth {
    /// Focused social composers (Notes, Polls, Voice, Workouts).
    Compact,
    /// Standard media & form composers (Photos, Videos, Live, Pins, Events).
    #[default]
    Standard,
    /// Multi-pane or rich-canvas studios (Articles, Wiki, Stories, Calendar).
    Studio,
}

impl ComposerWidth {
    pub const fn max_w_class(self) -> &'static str {
        match self {
            Self::Compact => "max-w-2xl",
            Self::Standard => "max-w-3xl",
            Self::Studio => "max-w-5xl",
        }
    }
}

/// Compact draft / persistence status badge shown in the frosted composer header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComposerDraftBadge {
    Dirty,
    Saving,
    Saved(String),
    Scheduled(String),
}

#[derive(Props, Clone, PartialEq)]
pub struct ComposerShellProps {
    /// Optional theme-tinted orb icon rendered in the frosted header.
    #[props(default)]
    pub action_icon: Option<Element>,
    /// Optional larger orb icon rendered in the sign-in/signer auth card.
    #[props(default)]
    pub auth_icon: Option<Element>,
    /// Optional Tailwind accent class applied to the orb icon container.
    #[props(default)]
    pub action_accent: Option<&'static str>,
    /// Primary heading displayed in the frosted header.
    pub title: String,
    /// Optional secondary subtitle (e.g. protocol kind hint or edit state).
    #[props(default)]
    pub subtitle: Option<String>,
    /// Content width preset.
    #[props(default)]
    pub width: ComposerWidth,
    /// Require both `CLIENT_INITIALIZED` and `HAS_SIGNER` before rendering body.
    #[props(default = true)]
    pub require_signer: bool,
    /// Fallback route for Back navigation when browser history is empty or auth
    /// gate is shown.
    #[props(default)]
    pub back_route: Option<NavigationTarget>,
    /// Custom Back handler (overrides default `go_back()` + discard modal).
    #[props(default)]
    pub on_back: Option<EventHandler<()>>,
    /// Primary submit CTA label (when `on_submit` is supplied).
    #[props(default = "Post".to_string())]
    pub submit_label: String,
    /// Label shown while `is_submitting` is true.
    #[props(default = "Publishing…".to_string())]
    pub submitting_label: String,
    /// Whether the header submit CTA is enabled.
    #[props(default = false)]
    pub can_submit: bool,
    /// Whether a publish operation is currently in flight.
    #[props(default = false)]
    pub is_submitting: bool,
    /// Optional header submit handler; omit when an embedded form owns its submit bar.
    #[props(default)]
    pub on_submit: Option<EventHandler<()>>,
    /// Optional extra controls placed left of the primary CTA (e.g. Write/Preview toggle, Save Draft).
    #[props(default)]
    pub header_actions: Option<Element>,
    /// Optional draft/autosave pill displayed beside the title.
    #[props(default)]
    pub draft_badge: Option<ComposerDraftBadge>,
    /// Optional dismissible error banner rendered at the top of the body.
    #[props(default)]
    pub error: Option<String>,
    /// Optional callback when the error banner dismiss button is clicked.
    #[props(default)]
    pub on_dismiss_error: Option<EventHandler<()>>,
    /// When true and no custom `on_back` is given, Back prompts before discarding.
    #[props(default = false)]
    pub has_unsaved_changes: bool,
    /// Main composer body.
    pub children: Element,
}

#[component]
pub fn ComposerShell(props: ComposerShellProps) -> Element {
    let navigator = use_navigator();
    let mut show_discard_confirm = use_signal(|| false);

    let client_initialized = *nostr_client::CLIENT_INITIALIZED.read();
    let has_signer = *HAS_SIGNER.read();
    let is_authenticated = auth_store::AUTH_STATE.read().is_authenticated;

    let back_route = props.back_route.clone();
    let on_back_prop = props.on_back;
    let has_unsaved = props.has_unsaved_changes;
    let navigate_back = move || {
        if navigator.can_go_back() {
            navigator.go_back();
        } else if let Some(ref route) = back_route {
            navigator.push(route.clone());
        } else {
            navigator.push(route_paths::home());
        }
    };

    let navigate_back_for_confirm = navigate_back.clone();
    let handle_back_click = move |_| {
        if let Some(handler) = on_back_prop {
            handler.call(());
            return;
        }
        if has_unsaved {
            show_discard_confirm.set(true);
        } else {
            navigate_back();
        }
    };

    let on_submit_prop = props.on_submit;
    let can_submit = props.can_submit;
    let is_submitting = props.is_submitting;
    let handle_keydown = move |e: KeyboardEvent| {
        if let Some(handler) = on_submit_prop
            && can_submit
            && !is_submitting
            && e.key() == Key::Enter
            && (e.modifiers().ctrl() || e.modifiers().meta())
        {
            e.prevent_default();
            handler.call(());
        }
    };

    let width_class = props.width.max_w_class();
    let accent = props.action_accent.unwrap_or_default();

    rsx! {
        div {
            class: "min-h-dynamic-screen bg-background pb-mobile-shell sm:pb-safe-player",
            onkeydown: handle_keydown,
            // Frosted sticky composer header
            header { class: "sticky top-0 z-20 bg-background/85 backdrop-blur-xl border-b border-border/80 pt-safe-top lg:pt-0",
                div { class: "{width_class} mx-auto px-3 sm:px-5 h-14 flex items-center justify-between gap-2.5",
                    div { class: "flex items-center gap-2.5 min-w-0",
                        button {
                            r#type: "button",
                            aria_label: "Go back",
                            title: "Back",
                            class: "p-2 -ml-1 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer shrink-0",
                            onclick: handle_back_click,
                            ArrowLeftIcon { class: "w-5 h-5".to_string() }
                        }
                        if let Some(icon) = props.action_icon {
                            span {
                                class: "w-8 h-8 rounded-full nb-orb-surface {accent} flex items-center justify-center shrink-0",
                                aria_hidden: "true",
                                {icon}
                            }
                        }
                        div { class: "min-w-0",
                            div { class: "flex items-center gap-2 min-w-0",
                                h1 { class: "text-base sm:text-lg font-bold tracking-tight text-foreground truncate",
                                    "{props.title}"
                                }
                                if let Some(ref badge) = props.draft_badge {
                                    ComposerDraftPill { badge: badge.clone() }
                                }
                            }
                            if let Some(ref sub) = props.subtitle {
                                p { class: "text-[11px] text-muted-foreground truncate hidden sm:block leading-tight",
                                    "{sub}"
                                }
                            }
                        }
                    }

                    div { class: "flex items-center gap-2 shrink-0",
                        if let Some(extra) = props.header_actions {
                            {extra}
                        }
                        if let Some(on_submit) = on_submit_prop {
                            button {
                                r#type: "button",
                                disabled: !can_submit || is_submitting,
                                title: if can_submit && !is_submitting { "Publish (Ctrl/Cmd + Enter)" } else { "" },
                                class: if can_submit && !is_submitting {
                                    "px-4 sm:px-5 py-1.5 rounded-full text-sm font-semibold text-white bg-gradient-to-br from-blue-500 to-blue-600 hover:from-blue-600 hover:to-blue-700 shadow-sm shadow-blue-500/25 active:scale-[0.98] transition flex items-center gap-1.5 cursor-pointer"
                                } else {
                                    "px-4 sm:px-5 py-1.5 rounded-full text-sm font-semibold bg-muted text-muted-foreground cursor-not-allowed transition flex items-center gap-1.5"
                                },
                                onclick: move |_| {
                                    if can_submit && !is_submitting {
                                        on_submit.call(());
                                    }
                                },
                                if is_submitting {
                                    SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                                    span { "{props.submitting_label}" }
                                } else {
                                    span { "{props.submit_label}" }
                                }
                            }
                        }
                    }
                }
            }

            // Unified initialization + signer readiness gate
            if props.require_signer && !client_initialized {
                div { class: "{width_class} mx-auto px-4 py-12",
                    ClientInitializing {}
                }
            } else if props.require_signer && !has_signer {
                div { class: "{width_class} mx-auto px-4 py-10",
                    ComposerAuthCard {
                        auth_icon: props.auth_icon,
                        action_accent: props.action_accent,
                        title: props.title.clone(),
                        is_read_only_session: is_authenticated,
                        back_route: props.back_route.clone(),
                    }
                }
            } else {
                div { class: "{width_class} mx-auto px-3 sm:px-5 py-5 sm:py-6 space-y-5",
                    if let Some(ref err) = props.error {
                        div {
                            role: "alert",
                            class: "p-3.5 rounded-2xl bg-destructive/10 border border-destructive/25 text-destructive text-sm flex items-start gap-2.5",
                            AlertTriangleIcon { class: "w-4 h-4 shrink-0 mt-0.5".to_string() }
                            span { class: "flex-1 leading-snug", "{err}" }
                            if let Some(on_dismiss) = props.on_dismiss_error {
                                button {
                                    r#type: "button",
                                    aria_label: "Dismiss error",
                                    class: "p-1 rounded-lg hover:bg-destructive/15 transition cursor-pointer shrink-0",
                                    onclick: move |_| on_dismiss.call(()),
                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                }
                            }
                        }
                    }
                    {props.children}
                }
            }
        }

        if *show_discard_confirm.read() {
            ConfirmModal {
                title: "Discard unsaved changes?".to_string(),
                message: "You have unsaved edits in this composer. Leave without publishing?"
                    .to_string(),
                confirm_text: Some("Discard".to_string()),
                cancel_text: Some("Keep editing".to_string()),
                on_confirm: move |_| {
                    show_discard_confirm.set(false);
                    navigate_back_for_confirm();
                },
                on_cancel: move |_| show_discard_confirm.set(false),
            }
        }
    }
}

#[component]
fn ComposerDraftPill(badge: ComposerDraftBadge) -> Element {
    match badge {
        ComposerDraftBadge::Dirty => rsx! {
            span { class: "hidden sm:inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-medium bg-amber-500/12 text-amber-600 dark:text-amber-400 shrink-0",
                span { class: "w-1.5 h-1.5 rounded-full bg-amber-500" }
                "Unsaved"
            }
        },
        ComposerDraftBadge::Saving => rsx! {
            span { class: "hidden sm:inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-medium bg-muted text-muted-foreground shrink-0",
                SpinnerIcon { class: "w-3 h-3 animate-spin".to_string() }
                "Saving…"
            }
        },
        ComposerDraftBadge::Saved(label) => rsx! {
            span { class: "hidden sm:inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-medium bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 shrink-0",
                CheckIcon { class: "w-3 h-3".to_string() }
                "{label}"
            }
        },
        ComposerDraftBadge::Scheduled(label) => rsx! {
            span { class: "hidden sm:inline-flex items-center gap-1 px-2 py-0.5 rounded-full text-[11px] font-medium bg-blue-500/12 text-blue-500 shrink-0",
                "{label}"
            }
        },
    }
}

/// Clean sign-in / signer-required card shown when a composer is opened without
/// an active Nostr signing capability.
#[component]
pub fn ComposerAuthCard(
    #[props(default)] auth_icon: Option<Element>,
    #[props(default)] action_accent: Option<&'static str>,
    title: String,
    #[props(default = false)] is_read_only_session: bool,
    #[props(default)] back_route: Option<NavigationTarget>,
) -> Element {
    let heading = if is_read_only_session {
        "Signer Required to Publish"
    } else {
        "Sign In to Create"
    };
    let description = if is_read_only_session {
        format!(
            "You're browsing in read-only mode. Connect a Nostr signer (extension, Amber, bunker, or key) in Settings to publish with {}.",
            title
        )
    } else {
        format!(
            "Sign in with your Nostr identity to publish from {}.",
            title
        )
    };
    let primary_route: NavigationTarget = if is_read_only_session {
        route_paths::settings().into()
    } else {
        route_paths::welcome().into()
    };
    let primary_label = if is_read_only_session {
        "Open Signer Settings"
    } else {
        "Sign In"
    };
    let fallback: NavigationTarget = back_route.unwrap_or_else(|| route_paths::home().into());
    let accent = action_accent.unwrap_or_default();

    rsx! {
        div { class: "max-w-md mx-auto rounded-3xl bg-card border border-border p-6 sm:p-8 text-center space-y-4 shadow-sm",
            div { class: "flex justify-center",
                if let Some(icon) = auth_icon {
                    span { class: "w-14 h-14 rounded-full nb-orb-surface {accent} flex items-center justify-center",
                        {icon}
                    }
                } else {
                    span { class: "w-14 h-14 rounded-full bg-blue-500/12 text-blue-500 flex items-center justify-center",
                        LockIcon { class: "w-7 h-7".to_string() }
                    }
                }
            }
            div { class: "space-y-1.5",
                h2 { class: "text-lg font-bold text-foreground", "{heading}" }
                p { class: "text-sm text-muted-foreground leading-relaxed", "{description}" }
            }
            div { class: "flex flex-col sm:flex-row items-center justify-center gap-2.5 pt-2",
                Link {
                    to: primary_route,
                    class: "w-full sm:w-auto px-5 py-2.5 rounded-full text-sm font-semibold text-white bg-gradient-to-br from-blue-500 to-blue-600 hover:from-blue-600 hover:to-blue-700 shadow-sm shadow-blue-500/25 transition",
                    "{primary_label}"
                }
                Link {
                    to: fallback,
                    class: "w-full sm:w-auto px-5 py-2.5 rounded-full text-sm font-medium border border-border text-foreground hover:bg-accent transition",
                    "Go Back"
                }
            }
        }
    }
}
