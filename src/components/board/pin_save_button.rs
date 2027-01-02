//! Reusable §15 Pin Save Button
//! O(1) reactive pinned indicator backed by `USER_PINS_BY_TARGET` that opens `PinToBoardModal`.
use super::item_selector::PinToBoardModal;
use crate::components::icons::PinIcon;
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::pin_boards_store::{
    boards_for_target_reactive, hydrate_user_pins_if_needed, is_target_pinned_reactive,
    BoardDomainId, PinContentType, PinGeoHint, PinReference, USER_PINS_HYDRATED,
};
use dioxus::prelude::*;

#[derive(Props, Clone, PartialEq)]
pub struct PinSaveButtonProps {
    pub content_type: PinContentType,
    pub reference: PinReference,
    #[props(default)]
    pub title: Option<String>,
    #[props(default)]
    pub image: Option<String>,
    #[props(default)]
    pub geo: Option<PinGeoHint>,
    #[props(default)]
    pub domain_preset: Option<BoardDomainId>,
    #[props(default)]
    pub initial_tags: Vec<String>,
    /// Label shown when not yet pinned (e.g., "Save to Cookbook", "Add to Trip", "Pin").
    #[props(default)]
    pub label: Option<String>,
    /// Label shown when already pinned (defaults to "Saved" or "Pinned").
    #[props(default)]
    pub saved_label: Option<String>,
    /// Render compact icon-only pill
    #[props(default = false)]
    pub icon_only: bool,
    /// Optional custom Tailwind class override
    #[props(default)]
    pub class: Option<String>,
}

/// Design Guide §15 Tier-2/Tier-3 Pin Save Button.
/// Performs a zero-network O(1) reactive check against `USER_PINS_BY_TARGET`.
#[component]
pub fn PinSaveButton(props: PinSaveButtonProps) -> Element {
    let mut show_modal = use_signal(|| false);
    let has_signer = *HAS_SIGNER.read();

    use_effect(use_reactive!(|has_signer| {
        if has_signer && !*USER_PINS_HYDRATED.peek() {
            spawn(async {
                hydrate_user_pins_if_needed().await;
            });
        }
    }));

    if !has_signer {
        return rsx! {};
    }

    let d_tag = props.reference.d_tag_value();
    let is_pinned = is_target_pinned_reactive(&d_tag);
    let board_count = boards_for_target_reactive(&d_tag).len();

    let button_class = props.class.clone().unwrap_or_else(|| {
        if props.icon_only {
            if is_pinned {
                "p-2 rounded-full bg-primary/15 text-primary hover:bg-primary/20 transition cursor-pointer"
                    .to_string()
            } else {
                "p-2 rounded-full hover:bg-accent text-muted-foreground hover:text-foreground transition cursor-pointer"
                    .to_string()
            }
        } else if is_pinned {
            "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-semibold bg-primary/15 text-primary border border-primary/30 hover:bg-primary/20 transition cursor-pointer"
                .to_string()
        } else {
            "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full text-xs font-semibold border border-border bg-background hover:bg-accent text-foreground transition cursor-pointer"
                .to_string()
        }
    });

    let idle_text = props.label.clone().unwrap_or_else(|| "Save".to_string());
    let active_text = props.saved_label.clone().unwrap_or_else(|| {
        if board_count > 1 {
            format!("Saved ({board_count})")
        } else {
            "Saved".to_string()
        }
    });
    let tooltip = if is_pinned {
        active_text.clone()
    } else {
        idle_text.clone()
    };

    rsx! {
        button {
            r#type: "button",
            class: "{button_class}",
            title: "{tooltip}",
            aria_label: "{tooltip}",
            onclick: move |e: MouseEvent| {
                e.stop_propagation();
                show_modal.set(true);
            },
            PinIcon {
                class: if props.icon_only { "w-4 h-4".to_string() } else { "w-3.5 h-3.5".to_string() },
                filled: is_pinned,
            }
            if !props.icon_only {
                span {
                    if is_pinned { "{active_text}" } else { "{idle_text}" }
                }
            }
        }
        if *show_modal.read() {
            PinToBoardModal {
                content_type: props.content_type.clone(),
                reference: props.reference.clone(),
                title: props.title.clone(),
                image: props.image.clone(),
                geo: props.geo,
                domain_preset: props.domain_preset,
                initial_tags: props.initial_tags.clone(),
                on_close: move |_| show_modal.set(false),
            }
        }
    }
}
