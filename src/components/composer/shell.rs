//! Root `Route`/`CreateAction`-typed wrapper over `nostrblue_shared_ui::ComposerShell`.

use crate::components::create_launcher::render_create_action_icon;
use crate::routes::Route;
use crate::stores::create_menu_store::CreateAction;
use dioxus::prelude::*;
pub use nostrblue_shared_ui::components::composer::shell::{ComposerDraftBadge, ComposerWidth};

#[derive(Props, Clone, PartialEq)]
pub struct ComposerShellProps {
    /// Optional `CreateAction` driving the header's theme-tinted orb icon.
    #[props(default)]
    pub action: Option<CreateAction>,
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
    pub back_route: Option<Route>,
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
    let action_icon = props
        .action
        .map(|a| render_create_action_icon(a, "w-4 h-4"));
    let auth_icon = props
        .action
        .map(|a| render_create_action_icon(a, "w-7 h-7"));
    let action_accent = props.action.map(CreateAction::accent_class);
    let back_route = props
        .back_route
        .map(|r| NavigationTarget::Internal(r.to_string()));

    rsx! {
        nostrblue_shared_ui::components::composer::shell::ComposerShell {
            action_icon,
            auth_icon,
            action_accent,
            title: props.title,
            subtitle: props.subtitle,
            width: props.width,
            require_signer: props.require_signer,
            back_route,
            on_back: props.on_back,
            submit_label: props.submit_label,
            submitting_label: props.submitting_label,
            can_submit: props.can_submit,
            is_submitting: props.is_submitting,
            on_submit: props.on_submit,
            header_actions: props.header_actions,
            draft_badge: props.draft_badge,
            error: props.error,
            on_dismiss_error: props.on_dismiss_error,
            has_unsaved_changes: props.has_unsaved_changes,
            {props.children}
        }
    }
}
