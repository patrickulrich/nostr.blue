//! Modal for customizing preferred reaction emojis
//! Supports drag-to-reorder and adding both standard unicode and NIP-30 custom emojis
use crate::components::icons::{SettingsIcon, XIcon};
use crate::components::EmojiPicker;
use crate::stores::emoji_store::{CustomEmojisStoreStoreExt, CUSTOM_EMOJIS};
use crate::stores::reactions_store::{
    save_preferred_reactions, PreferredReaction, MAX_REACTIONS, PREFERRED_REACTIONS,
};
use crate::utils::custom_emoji::EmojiSelection;
use dioxus::prelude::*;
use crate::components::modal::DialogTitle;
use crate::components::Modal;
use crate::components::modal::ModalSize;
/// Check if a reaction already exists in the list (by emoji content or shortcode)
fn is_duplicate_reaction(
    reactions: &[PreferredReaction],
    new_reaction: &PreferredReaction,
) -> bool {
    reactions.iter().any(|r| match (r, new_reaction) {
        (PreferredReaction::Standard { emoji: a }, PreferredReaction::Standard { emoji: b }) => {
            a == b
        }
        (
            PreferredReaction::Custom { shortcode: a, .. },
            PreferredReaction::Custom { shortcode: b, .. },
        ) => a == b,
        _ => false,
    })
}
#[derive(Props, Clone, PartialEq)]
pub struct ReactionDefaultsModalProps {
    pub on_close: EventHandler<()>,
}
#[component]
pub fn ReactionDefaultsModal(props: ReactionDefaultsModalProps) -> Element {
    let open = use_signal(|| true);
    let mut local_reactions = use_signal(|| PREFERRED_REACTIONS.read().clone());
    let mut new_emoji_input = use_signal(String::new);
    let mut saving = use_signal(|| false);
    let mut error_msg = use_signal(|| None::<String>);
    let mut dragging_index = use_signal(|| None::<usize>);
    let mut drag_over_index = use_signal(|| None::<usize>);
    let mut touch_dragging_index = use_signal(|| None::<usize>);
    let mut touch_over_index = use_signal(|| None::<usize>);
    let mut is_touch_dragging = use_signal(|| false);
    let mut add_emoji_from_input = move |_| {
        let input = new_emoji_input.read().trim().to_string();
        if input.is_empty() || local_reactions.read().len() >= MAX_REACTIONS {
            return;
        }
        let reaction = if input.starts_with(':') && input.ends_with(':') && input.len() > 2 {
            let shortcode = input[1..input.len() - 1].to_string();
            let custom_emojis_store = CUSTOM_EMOJIS.resolve();
            let custom_emojis_data = custom_emojis_store.data();
            let custom_emojis_list = custom_emojis_data.read();
            let found_emoji = custom_emojis_list.iter().find(|e| e.shortcode == shortcode);
            if let Some(emoji) = found_emoji {
                PreferredReaction::Custom {
                    shortcode: shortcode.clone(),
                    url: emoji.image_url.clone(),
                }
            } else {
                error_msg.set(Some(format!(
                    "Custom emoji :{}: not found in your emoji list",
                    shortcode,
                )));
                return;
            }
        } else {
            PreferredReaction::Standard { emoji: input }
        };
        if is_duplicate_reaction(&local_reactions.read(), &reaction) {
            error_msg.set(Some("This emoji is already in your list".to_string()));
            return;
        }
        local_reactions.write().push(reaction);
        new_emoji_input.set(String::new());
        error_msg.set(None);
    };
    let add_emoji_from_picker = move |emoji: EmojiSelection| {
        if local_reactions.read().len() >= MAX_REACTIONS {
            return;
        }
        let reaction = match emoji {
            EmojiSelection::Custom { shortcode, url, .. } => {
                PreferredReaction::Custom { shortcode, url }
            }
            EmojiSelection::Native { emoji } => PreferredReaction::Standard {
                emoji: emoji.trim().to_string(),
            },
        };
        if !is_duplicate_reaction(&local_reactions.read(), &reaction) {
            local_reactions.write().push(reaction);
            error_msg.set(None);
        }
    };
    let handle_save = move |_| {
        saving.set(true);
        error_msg.set(None);
        let reactions = local_reactions.read().clone();
        spawn(async move {
            match save_preferred_reactions(reactions).await {
                Ok(_) => {
                    props.on_close.call(());
                }
                Err(e) => {
                    error_msg.set(Some(e));
                    saving.set(false);
                }
            }
        });
    };
    let reactions_count = local_reactions.read().len();
    let can_add_more = reactions_count < MAX_REACTIONS;
    rsx! {
        Modal {
            open: open,
            size: ModalSize::Md,
            class: "p-6 max-h-[90vh] overflow-y-auto scrollbar-styled".to_string(),
            on_close: Some(EventHandler::new(move |_| {
                if !*saving.read() {
                    props.on_close.call(());
                }
            })),
            div { class: "flex items-center justify-between mb-4",
                div { class: "flex items-center gap-2",
                    SettingsIcon { class: "w-5 h-5 text-muted-foreground" }
                    DialogTitle { class: "text-xl font-semibold text-foreground",
                        "Customize Reactions"
                    }
                }
                button {
                    r#type: "button",
                    aria_label: "Close",
                    class: "p-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer disabled:opacity-50",
                    onclick: move |_| props.on_close.call(()),
                    disabled: *saving.read(),
                    XIcon { class: "w-5 h-5".to_string() }
                }
            }
            p { class: "text-sm text-muted-foreground mb-4",
                "Drag to reorder (touch and hold on mobile). First emoji is your default reaction."
            }
            div { class: "flex flex-wrap gap-2 p-3 bg-muted/60 border border-border rounded-xl mb-4 min-h-[60px]",
                for (index , reaction) in local_reactions.read().iter().cloned().enumerate() {
                    div {
                        key: "{reaction.display()}",
                        id: "reaction-item-{index}",
                        class: "relative group",
                        draggable: "true",
                        ondragstart: move |e| {
                            dragging_index.set(Some(index));
                            let _ = e.data_transfer().set_data("text/plain", &index.to_string());
                        },
                        ondragend: move |_| {
                            dragging_index.set(None);
                            drag_over_index.set(None);
                        },
                        ondragover: move |e| {
                            e.prevent_default();
                            drag_over_index.set(Some(index));
                        },
                        ondragleave: move |_| {
                            if drag_over_index() == Some(index) {
                                drag_over_index.set(None);
                            }
                        },
                        ondrop: move |e| {
                            e.prevent_default();
                            if let Some(from_str) = e.data_transfer().get_data("text/plain")
                                && let Ok(from_idx) = from_str.parse::<usize>() {
                                    local_reactions
                                        .with_mut(|list| {
                                            if from_idx != index && from_idx < list.len()
                                                && index < list.len()
                                            {
                                                let item = list.remove(from_idx);
                                                let insert_idx = if from_idx < index {
                                                    index - 1
                                                } else {
                                                    index
                                                };
                                                let insert_idx = insert_idx.min(list.len());
                                                list.insert(insert_idx, item);
                                            }
                                        });
                                }
                            drag_over_index.set(None);
                        },
                        ontouchstart: move |_| {
                            touch_dragging_index.set(Some(index));
                            touch_over_index.set(Some(index));
                            is_touch_dragging.set(true);
                        },
                        ontouchmove: move |e| {
                            if !*is_touch_dragging.read() {
                                return;
                            }
                            e.prevent_default();
                            #[cfg(feature = "web")]
                            if let Some(touch) = e.touches().first() {
                                let coords = touch.client_coordinates();
                                let x = coords.x;
                                let y = coords.y;
                                if let Some(window) = web_sys::window()
                                    && let Some(document) = window.document()
                                        && let Some(element) = document
                                            .element_from_point(x as f32, y as f32)
                                        {
                                            let mut current = Some(element);
                                            while let Some(el) = current {
                                                if let Some(id) = el.get_attribute("id")
                                                    && id.starts_with("reaction-item-") {
                                                        if let Ok(target_idx) = id
                                                            .replace("reaction-item-", "")
                                                            .parse::<usize>()
                                                        {
                                                            touch_over_index.set(Some(target_idx));
                                                        }
                                                        break;
                                                    }
                                                current = el.parent_element();
                                            }
                                        }
                            }
                        },
                        ontouchend: move |_| {
                            if !*is_touch_dragging.read() {
                                return;
                            }
                            if let (Some(from_idx), Some(to_idx)) = (
                                *touch_dragging_index.read(),
                                *touch_over_index.read(),
                            )
                                && from_idx != to_idx {
                                    local_reactions
                                        .with_mut(|list| {
                                            if from_idx < list.len() && to_idx < list.len() {
                                                let item = list.remove(from_idx);
                                                let insert_idx = if from_idx < to_idx {
                                                    to_idx - 1
                                                } else {
                                                    to_idx
                                                };
                                                let insert_idx = insert_idx.min(list.len());
                                                list.insert(insert_idx, item);
                                            }
                                        });
                                }
                            touch_dragging_index.set(None);
                            touch_over_index.set(None);
                            is_touch_dragging.set(false);
                        },
                        ontouchcancel: move |_| {
                            touch_dragging_index.set(None);
                            touch_over_index.set(None);
                            is_touch_dragging.set(false);
                        },
                        div {
                            class: format!(
                                "p-2 bg-card border border-border rounded-lg cursor-move transition-all {} {}",
                                if dragging_index() == Some(index) || touch_dragging_index() == Some(index) {
                                    "opacity-50 scale-95"
                                } else {
                                    "opacity-100"
                                },
                                if (drag_over_index() == Some(index) && dragging_index() != Some(index))
                                    || (touch_over_index() == Some(index)
                                        && touch_dragging_index() != Some(index) && *is_touch_dragging.read())
                                {
                                    "ring-2 ring-blue-500 ring-offset-2"
                                } else {
                                    ""
                                },
                            ),
                            if index == 0 {
                                span { class: "absolute -top-2 left-1/2 -translate-x-1/2 text-[9px] bg-blue-500 text-white px-1.5 py-0.5 rounded-full whitespace-nowrap font-medium",
                                    "DEFAULT"
                                }
                            }
                            match &reaction {
                                PreferredReaction::Standard { emoji } => rsx! {
                                    span { class: "text-2xl select-none", "{emoji}" }
                                },
                                PreferredReaction::Custom { shortcode, url } => rsx! {
                                    if url.is_empty() {
                                        span { class: "text-sm text-muted-foreground", ":{shortcode}:" }
                                    } else {
                                        img {
                                            class: "w-7 h-7 object-contain",
                                            src: "{url}",
                                            alt: ":{shortcode}:",
                                            loading: "lazy",
                                        }
                                    }
                                },
                            }
                            button {
                                r#type: "button",
                                aria_label: "Remove reaction",
                                class: "absolute -top-1 -right-1 w-5 h-5 bg-destructive text-destructive-foreground hover:opacity-90 rounded-full opacity-0 group-hover:opacity-100 transition-opacity flex items-center justify-center shadow cursor-pointer",
                                onclick: move |e| {
                                    e.stop_propagation();
                                    local_reactions.write().remove(index);
                                },
                                XIcon { class: "w-3 h-3".to_string() }
                            }
                        }
                    }
                }
                if local_reactions.read().is_empty() {
                    div { class: "w-full text-center text-muted-foreground py-4 text-sm",
                        "No reactions added. Add some below!"
                    }
                }
            }
            div { class: "text-xs text-muted-foreground mb-3 text-right tabular-nums",
                "{reactions_count} / {MAX_REACTIONS} reactions"
            }
            div { class: "mb-4",
                label { class: "block text-sm font-medium text-foreground mb-2",
                    "Add emoji:"
                }
                div { class: "flex gap-2",
                    EmojiPicker {
                        on_emoji_selected: add_emoji_from_picker,
                        icon_only: true,
                    }
                    input {
                        class: "flex-1 px-3 py-2 border border-border rounded-lg bg-background text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500 focus:border-transparent",
                        placeholder: "Type emoji or :shortcode:",
                        value: "{new_emoji_input}",
                        disabled: !can_add_more,
                        oninput: move |e| new_emoji_input.set(e.value()),
                        onkeypress: move |e| {
                            if e.key() == Key::Enter {
                                add_emoji_from_input(());
                            }
                        },
                    }
                    button {
                        r#type: "button",
                        class: "px-4 py-2 bg-blue-500 hover:bg-blue-600 text-white rounded-lg font-medium disabled:opacity-50 disabled:cursor-not-allowed cursor-pointer",
                        disabled: !can_add_more || new_emoji_input.read().trim().is_empty(),
                        onclick: move |_| add_emoji_from_input(()),
                        "Add"
                    }
                }
                p { class: "text-xs text-muted-foreground mt-1",
                    "Use :shortcode: format for custom emojis from your emoji list"
                }
            }
            if let Some(err) = error_msg.read().as_ref() {
                div { class: "bg-destructive/10 border border-destructive/25 rounded-xl p-3 mb-4",
                    p { class: "text-destructive text-sm", "{err}" }
                }
            }
            div { class: "flex justify-between items-center pt-3 border-t border-border",
                button {
                    r#type: "button",
                    class: "text-sm text-muted-foreground hover:text-foreground transition cursor-pointer",
                    onclick: move |_| {
                        local_reactions.set(crate::stores::reactions_store::default_reactions());
                    },
                    disabled: *saving.read(),
                    "Reset to defaults"
                }
                div { class: "flex gap-2",
                    button {
                        r#type: "button",
                        class: "px-4 py-2 text-muted-foreground hover:text-foreground hover:bg-accent rounded-full transition cursor-pointer",
                        onclick: move |_| props.on_close.call(()),
                        disabled: *saving.read(),
                        "Cancel"
                    }
                    button {
                        r#type: "button",
                        class: "px-5 py-2 bg-blue-500 hover:bg-blue-600 text-white rounded-full font-semibold disabled:opacity-50 cursor-pointer",
                        disabled: *saving.read() || local_reactions.read().is_empty(),
                        onclick: handle_save,
                        if *saving.read() {
                            "Saving..."
                        } else {
                            "Save"
                        }
                    }
                }
            }
        }
    }
}
