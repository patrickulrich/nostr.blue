//! Modal for customizing the global `+` create launcher (6 primary double-arc
//! slots, curated `More` sub-menu, hidden catalog, and context-aware keystone).

use crate::components::create_launcher::render_create_action_icon;
use crate::components::icons::{SettingsIcon, XIcon};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::Modal;
use crate::stores::create_menu_store::{
    save_create_menu_preferences, CreateAction, CreateMenuPreferencesData, CREATE_MENU_PREFS,
    DEFAULT_MORE_ACTIONS, DEFAULT_PRIMARY_ACTIONS, KEYSTONE_SLOT_INDEX, PRIMARY_CREATE_SLOTS,
};
use dioxus::prelude::*;

#[derive(Props, Clone, PartialEq)]
pub struct CreateMenuCustomizerModalProps {
    pub on_close: EventHandler<()>,
}

#[component]
pub fn CreateMenuCustomizerModal(props: CreateMenuCustomizerModalProps) -> Element {
    let open = use_signal(|| true);
    let initial = CREATE_MENU_PREFS.peek().clone();
    let initial_primary = initial.resolved_primary().to_vec();
    let initial_more = initial.resolved_more(&initial_primary);

    let mut local_primary = use_signal(move || initial_primary);
    let mut local_more = use_signal(move || initial_more);
    let mut local_context_aware = use_signal(move || initial.context_aware);
    let mut saving = use_signal(|| false);

    let available_all = CreateAction::available();
    let hidden_actions: Vec<CreateAction> = {
        let prim = local_primary.read();
        let more = local_more.read();
        available_all
            .into_iter()
            .filter(|a| !prim.contains(a) && !more.contains(a))
            .collect()
    };

    let handle_save = move |_| {
        saving.set(true);
        let prev = CREATE_MENU_PREFS.peek().clone();
        let prim = local_primary.read().clone();
        let more = local_more.read().clone();
        let ctx_aware = *local_context_aware.read();
        let updated = CreateMenuPreferencesData::from_edited_preserving_unavailable(
            &prev, &prim, &more, ctx_aware,
        );
        spawn(async move {
            save_create_menu_preferences(updated).await;
            saving.set(false);
            props.on_close.call(());
        });
    };

    rsx! {
        Modal {
            open,
            size: ModalSize::Lg,
            class: "p-0 max-h-[90vh] flex flex-col overflow-hidden".to_string(),
            on_close: Some(EventHandler::new(move |_| {
                if !*saving.read() {
                    props.on_close.call(());
                }
            })),

            // Header
            div { class: "flex items-center justify-between px-5 py-4 border-b border-border shrink-0",
                div { class: "flex items-center gap-2.5",
                    span { class: "w-8 h-8 rounded-full bg-blue-500/15 text-blue-500 flex items-center justify-center",
                        SettingsIcon { class: "w-4 h-4".to_string() }
                    }
                    div {
                        DialogTitle { class: "text-base font-bold text-foreground",
                            "Customize + Create Menu"
                        }
                        p { class: "text-xs text-muted-foreground",
                            "Reorder your 6 primary arc orbs and curate your More sub-menu"
                        }
                    }
                }
                button {
                    r#type: "button",
                    aria_label: "Close",
                    class: "p-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                    onclick: move |_| props.on_close.call(()),
                    XIcon { class: "w-4 h-4".to_string() }
                }
            }

            // Scrollable body
            div { class: "p-5 space-y-5 overflow-y-auto flex-1 scrollbar-styled",
                // Context-aware keystone toggle
                label { class: "flex items-center justify-between gap-3 p-3.5 rounded-xl border border-border bg-muted/35 cursor-pointer",
                    div { class: "min-w-0",
                        div { class: "text-sm font-semibold text-foreground",
                            "Context-aware center slot"
                        }
                        div { class: "text-xs text-muted-foreground",
                            "Automatically adapts the inner-center keystone orb to match the section you are browsing (or highlights it in place if already pinned)"
                        }
                    }
                    input {
                        r#type: "checkbox",
                        class: "h-4 w-4 rounded border-border accent-blue-500 cursor-pointer shrink-0",
                        checked: *local_context_aware.read(),
                        onchange: move |evt| local_context_aware.set(evt.checked()),
                    }
                }

                // Primary 6 slots (4 outer + 2 inner + pinned More)
                div { class: "space-y-2.5",
                    div { class: "flex items-center justify-between",
                        h3 { class: "text-sm font-semibold text-foreground",
                            "Primary 4 + 3 Arc (6 Quick Slots)"
                        }
                        span { class: "text-xs text-muted-foreground",
                            "Slot 7 is always More"
                        }
                    }
                    div { class: "space-y-1.5",
                        for (idx, action) in local_primary.read().iter().copied().enumerate() {
                            {
                                let slot_badge = match idx {
                                    0..=3 => format!("Outer {}", idx + 1),
                                    4 => "Inner L".to_string(),
                                    KEYSTONE_SLOT_INDEX => {
                                        if *local_context_aware.read() {
                                            "Keystone".to_string()
                                        } else {
                                            "Inner C".to_string()
                                        }
                                    }
                                    _ => format!("Slot {}", idx + 1),
                                };
                                let can_demote = !local_more.read().is_empty();
                                rsx! {
                                    div {
                                        key: "prim-{action.id()}",
                                        class: "flex items-center justify-between gap-2 px-3 py-2 rounded-xl border border-border bg-background",
                                        div { class: "flex items-center gap-2.5 min-w-0",
                                            span {
                                                class: "w-8 h-8 rounded-full {action.badge_bg_class()} {action.accent_class()} flex items-center justify-center shrink-0",
                                                {render_create_action_icon(action, "w-4 h-4")}
                                            }
                                            span { class: "text-sm font-medium text-foreground truncate",
                                                "{action.label()}"
                                            }
                                            span {
                                                class: if idx == KEYSTONE_SLOT_INDEX && *local_context_aware.read() {
                                                    "text-[11px] font-semibold px-2 py-0.5 rounded-full bg-blue-500/15 text-blue-500 shrink-0"
                                                } else {
                                                    "text-[11px] font-medium px-2 py-0.5 rounded-full bg-muted text-muted-foreground shrink-0"
                                                },
                                                "{slot_badge}"
                                            }
                                        }
                                        div { class: "flex items-center gap-1 shrink-0",
                                            button {
                                                r#type: "button",
                                                aria_label: "Move up",
                                                disabled: idx == 0,
                                                class: "px-2 py-1 text-xs rounded-lg bg-muted hover:bg-accent disabled:opacity-30 transition cursor-pointer",
                                                onclick: move |_| {
                                                    local_primary.with_mut(|list| {
                                                        if idx > 0 && idx < list.len() {
                                                            list.swap(idx, idx - 1);
                                                        }
                                                    });
                                                },
                                                "↑"
                                            }
                                            button {
                                                r#type: "button",
                                                aria_label: "Move down",
                                                disabled: idx + 1 >= PRIMARY_CREATE_SLOTS,
                                                class: "px-2 py-1 text-xs rounded-lg bg-muted hover:bg-accent disabled:opacity-30 transition cursor-pointer",
                                                onclick: move |_| {
                                                    local_primary.with_mut(|list| {
                                                        if idx + 1 < list.len() {
                                                            list.swap(idx, idx + 1);
                                                        }
                                                    });
                                                },
                                                "↓"
                                            }
                                            button {
                                                r#type: "button",
                                                disabled: !can_demote,
                                                title: "Swap into More sub-menu",
                                                class: "px-2.5 py-1 text-xs font-medium rounded-lg bg-muted hover:bg-accent text-muted-foreground hover:text-foreground disabled:opacity-30 transition cursor-pointer",
                                                onclick: move |_| {
                                                    let replacement = local_more.with_mut(|m| {
                                                        if m.is_empty() { None } else { Some(m.remove(0)) }
                                                    });
                                                    if let Some(next_action) = replacement {
                                                        let demoted = local_primary.with_mut(|p| {
                                                            let old = p[idx];
                                                            p[idx] = next_action;
                                                            old
                                                        });
                                                        local_more.write().insert(0, demoted);
                                                    }
                                                },
                                                "→ More"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Curated More Sub-Menu items
                div { class: "space-y-2.5",
                    div { class: "flex items-center justify-between",
                        h3 { class: "text-sm font-semibold text-foreground",
                            "More Sub-Menu ({local_more.read().len()})"
                        }
                        span { class: "text-xs text-muted-foreground",
                            "Tap +Arc to swap into primary"
                        }
                    }
                    div { class: "flex flex-wrap gap-2",
                        for (idx, action) in local_more.read().iter().copied().enumerate() {
                            div {
                                key: "more-edit-{action.id()}",
                                class: "inline-flex items-center gap-1.5 pl-2 pr-1.5 py-1.5 rounded-full border border-border bg-background text-xs",
                                span { class: "{action.accent_class()}",
                                    {render_create_action_icon(action, "w-3.5 h-3.5")}
                                }
                                span { class: "font-medium text-foreground", "{action.label()}" }
                                button {
                                    r#type: "button",
                                    aria_label: "Move left",
                                    disabled: idx == 0,
                                    class: "px-1 text-muted-foreground hover:text-foreground disabled:opacity-25 cursor-pointer",
                                    onclick: move |_| {
                                        local_more.with_mut(|m| {
                                            if idx > 0 && idx < m.len() {
                                                m.swap(idx, idx - 1);
                                            }
                                        });
                                    },
                                    "‹"
                                }
                                button {
                                    r#type: "button",
                                    title: "Promote to primary arc",
                                    class: "px-2 py-0.5 rounded-full bg-blue-500/15 text-blue-500 hover:bg-blue-500 hover:text-white font-semibold transition cursor-pointer",
                                    onclick: move |_| {
                                        local_more.with_mut(|m| m.retain(|a| *a != action));
                                        let displaced = local_primary.with_mut(|p| {
                                            let old = p[KEYSTONE_SLOT_INDEX];
                                            p[KEYSTONE_SLOT_INDEX] = action;
                                            old
                                        });
                                        local_more.write().insert(0, displaced);
                                    },
                                    "+Arc"
                                }
                                button {
                                    r#type: "button",
                                    aria_label: "Hide from More",
                                    title: "Hide from More",
                                    class: "px-1 text-muted-foreground hover:text-destructive cursor-pointer",
                                    onclick: move |_| {
                                        local_more.with_mut(|m| m.retain(|a| *a != action));
                                    },
                                    "×"
                                }
                            }
                        }
                    }
                }

                // Hidden / Opt-In Creators
                if !hidden_actions.is_empty() {
                    div { class: "space-y-2",
                        h3 { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                            "Additional Creators ({hidden_actions.len()})"
                        }
                        div { class: "flex flex-wrap gap-1.5",
                            for action in hidden_actions {
                                button {
                                    key: "hidden-{action.id()}",
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-2.5 py-1 rounded-full border border-dashed border-border text-xs text-muted-foreground hover:text-foreground hover:border-blue-500/50 transition cursor-pointer",
                                    onclick: move |_| {
                                        local_more.write().push(action);
                                    },
                                    span { "+ {action.label()}" }
                                }
                            }
                        }
                    }
                }
            }

            // Footer
            div { class: "flex items-center justify-between px-5 py-3.5 border-t border-border bg-muted/25 shrink-0",
                button {
                    r#type: "button",
                    class: "text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer",
                    onclick: move |_| {
                        local_primary.set(DEFAULT_PRIMARY_ACTIONS.to_vec());
                        let defaults_more: Vec<CreateAction> = DEFAULT_MORE_ACTIONS
                            .iter()
                            .copied()
                            .filter(|a| a.is_available())
                            .collect();
                        local_more.set(defaults_more);
                        local_context_aware.set(true);
                    },
                    "Reset to defaults"
                }
                div { class: "flex items-center gap-2",
                    button {
                        r#type: "button",
                        class: "px-3.5 py-2 text-xs font-medium rounded-xl border border-border hover:bg-accent transition cursor-pointer",
                        disabled: *saving.read(),
                        onclick: move |_| props.on_close.call(()),
                        "Cancel"
                    }
                    button {
                        r#type: "button",
                        class: "px-4 py-2 text-xs font-semibold rounded-xl bg-blue-500 hover:bg-blue-600 text-white shadow-sm disabled:opacity-50 transition cursor-pointer",
                        disabled: *saving.read(),
                        onclick: handle_save,
                        if *saving.read() { "Saving..." } else { "Save Menu" }
                    }
                }
            }
        }
    }
}
