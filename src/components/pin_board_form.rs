//! The pinboard form: create a board (Kind 30067), or edit one.

use crate::components::composer::{
    ComposerCard, ComposerField, ComposerShell, ComposerTagChips, ComposerWidth,
};
use crate::components::icons::XIcon;
use crate::components::MediaUploader;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::hooks::{calculate_multi_hash, use_unsaved_changes};
use crate::routes::Route;
use crate::stores::create_menu_store::CreateAction;
use crate::stores::nostr_client;
use crate::stores::pin_boards_store::{self, Pinboard, PinboardInput};
use dioxus::prelude::*;

/// The pinboard form. With `naddr`, it edits that board — loaded first, and
/// loaded again if the address changes; without one, it creates a board.
#[component]
pub fn PinBoardForm(naddr: Option<String>) -> Element {
    let navigator = use_navigator();
    let editing = naddr.is_some();
    // Back to the board being edited, or to the list of boards.
    let back_to = match naddr.clone() {
        Some(naddr) => Route::PinBoardDetail { naddr },
        None => Route::PinBoardsHome {},
    };
    let mut title = use_signal(String::new);
    let mut description = use_signal(String::new);
    let mut image_url = use_signal(|| None::<String>);
    let mut tags_list = use_signal(Vec::<String>::new);
    let mut collaborative = use_signal(|| false);
    let mut is_submitting = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    // The board being edited, once loaded.
    let mut board = use_signal(|| None::<Pinboard>);
    let mut loading = use_signal(|| editing);
    // Leaving with an edited form in hand asks first (on the web).
    let content_hash = use_memo(move || {
        let image = image_url.read().clone().unwrap_or_default();
        let tags_joined = tags_list.read().join(",");
        calculate_multi_hash(&[
            &title.read(),
            &description.read(),
            &image,
            &tags_joined,
            if *collaborative.read() { "collaborative" } else { "personal" },
        ])
    });
    let unsaved = use_unsaved_changes(content_hash);

    let stale = use_stale_guard();
    use_effect(use_reactive(&naddr, move |naddr| {
        let Some(naddr) = naddr else { return };
        if !*nostr_client::CLIENT_INITIALIZED.read() {
            return;
        }
        // A load that lands after the address changed is the previous
        // board's, and is dropped.
        let stamp = stale.bump();
        loading.set(true);
        spawn(async move {
            let fetched = pin_boards_store::fetch_pinboard_by_naddr(&naddr).await;
            if stale.is_stale(stamp) {
                return;
            }
            match fetched {
                Ok(Some(loaded)) => {
                    title.set(loaded.title.clone());
                    description.set(loaded.description.clone().unwrap_or_default());
                    image_url.set(loaded.image.clone());
                    tags_list.set(loaded.tags.clone());
                    collaborative.set(loaded.collaborative);
                    board.set(Some(loaded));
                    // What was loaded is what is stored: an unsaved change
                    // is an edit from here on.
                    unsaved.mark_saved(*content_hash.read());
                }
                Ok(None) => error.set(Some("Board not found".to_string())),
                Err(e) => error.set(Some(e)),
            }
            loading.set(false);
        });
    }));

    let submit_board = use_callback(move |_: ()| {
        if *is_submitting.peek() || *loading.peek() {
            return;
        }
        if title.read().trim().is_empty() {
            error.set(Some("Title is required".to_string()));
            return;
        }
        // An edit republishes under the board's own `d` tag.
        let d_tag = board.read().as_ref().map(|board| board.d_tag.clone());
        if editing && d_tag.is_none() {
            error.set(Some("Board not loaded".to_string()));
            return;
        }
        error.set(None);
        is_submitting.set(true);
        let tags: Vec<String> = tags_list.read().clone();
        let existing_kind_hints = board
            .read()
            .as_ref()
            .map(|b| b.kind_hints.clone())
            .unwrap_or_default();
        let existing_attachments = board
            .read()
            .as_ref()
            .map(|b| b.attachments.clone())
            .unwrap_or_default();
        let domain_id = nostrblue_protocol::pinboards::detect_board_domain(&tags, &existing_kind_hints);
        let kind_hints = if existing_kind_hints.is_empty() {
            nostrblue_protocol::pinboards::preset_for(domain_id)
                .kind_hint
                .into_iter()
                .collect()
        } else {
            existing_kind_hints
        };
        let input = PinboardInput {
            title: title.read().clone(),
            description: if description.read().is_empty() {
                None
            } else {
                Some(description.read().clone())
            },
            image: image_url.read().clone(),
            tags,
            kind_hints,
            attachments: existing_attachments,
            collaborative: *collaborative.read(),
        };
        spawn(async move {
            match pin_boards_store::publish_pinboard(input, d_tag.as_deref()).await {
                Ok(naddr) => {
                    unsaved.mark_saved(*content_hash.read());
                    navigator.push(Route::PinBoardDetail { naddr });
                }
                Err(e) => {
                    error.set(Some(e));
                    is_submitting.set(false);
                }
            }
        });
    });

    let can_submit = !*is_submitting.read()
        && !*loading.read()
        && !(editing && board.read().is_none())
        && !title.read().trim().is_empty();

    rsx! {
        ComposerShell {
            action: Some(CreateAction::PinBoard),
            title: if editing {
                "Edit Board".to_string()
            } else {
                "Create Board".to_string()
            },
            subtitle: Some("Kind 30067 · Curated pinboard collection".to_string()),
            width: ComposerWidth::Standard,
            back_route: Some(back_to),
            submit_label: if editing {
                "Save Changes".to_string()
            } else {
                "Create Board".to_string()
            },
            submitting_label: if editing {
                "Saving…".to_string()
            } else {
                "Creating…".to_string()
            },
            can_submit,
            is_submitting: *is_submitting.read(),
            on_submit: submit_board,
            error: error.read().clone(),
            on_dismiss_error: move |_| error.set(None),
            has_unsaved_changes: *unsaved.is_dirty.read(),

            if *loading.read() {
                ComposerCard {
                    div { class: "animate-pulse space-y-4",
                        div { class: "h-10 w-full bg-muted rounded-xl" }
                        div { class: "h-24 w-full bg-muted rounded-xl" }
                        div { class: "h-36 w-full bg-muted rounded-xl" }
                    }
                }
            } else if editing && board.read().is_none() {
                ComposerCard {
                    div { class: "text-center py-8 space-y-3",
                        p { class: "text-destructive text-sm font-medium", "Board not found" }
                        Link {
                            to: Route::PinBoardsHome {},
                            class: "text-blue-500 hover:underline text-sm font-medium",
                            "Back to Pinboards"
                        }
                    }
                }
            } else {
                form {
                    onsubmit: move |evt: Event<FormData>| {
                        evt.prevent_default();
                        submit_board.call(());
                    },
                    class: "space-y-5",

                    ComposerCard {
                        title: Some("Board Details".to_string()),

                        ComposerField { label: "Title".to_string(), required: true,
                            input {
                                class: "w-full px-3.5 py-2.5 border border-border rounded-xl bg-background text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                                r#type: "text",
                                placeholder: "My Awesome Collection",
                                value: "{title}",
                                oninput: move |evt| title.set(evt.value()),
                                required: true,
                            }
                        }

                        ComposerField { label: "Description".to_string(),
                            textarea {
                                class: "w-full px-3.5 py-2.5 border border-border rounded-xl bg-background text-sm focus:outline-hidden focus:ring-2 focus:ring-blue-500/50 resize-y",
                                rows: "3",
                                placeholder: "What is this board about?",
                                value: "{description}",
                                oninput: move |evt| description.set(evt.value()),
                            }
                        }

                        ComposerField { label: "Cover Image".to_string(),
                            div { class: "space-y-2.5",
                                if let Some(ref url) = *image_url.read() {
                                    div { class: "relative w-full h-44 rounded-xl overflow-hidden border border-border bg-muted",
                                        img {
                                            src: "{url}",
                                            alt: "Cover image",
                                            class: "w-full h-full object-cover",
                                        }
                                        button {
                                            r#type: "button",
                                            aria_label: "Remove cover image",
                                            class: "absolute top-2 right-2 p-1.5 rounded-full bg-black/70 text-white hover:bg-destructive transition cursor-pointer",
                                            onclick: move |_| image_url.set(None),
                                            XIcon { class: "w-4 h-4".to_string() }
                                        }
                                    }
                                }
                                MediaUploader {
                                    accept: "image/*",
                                    on_upload: move |url: String| image_url.set(Some(url)),
                                    button_label: "Upload cover image".to_string(),
                                }
                            }
                        }

                        ComposerField {
                            label: "Board Type Preset".to_string(),
                            helper: Some("Optional template that adds the matching tag and domain presentation.".to_string()),
                            div { class: "flex flex-wrap gap-1.5",
                                for preset in nostrblue_protocol::pinboards::BOARD_DOMAIN_PRESETS.iter() {
                                    {
                                        let canonical = preset.canonical_tag;
                                        let is_selected = if canonical.is_empty() {
                                            nostrblue_protocol::pinboards::detect_board_domain(&tags_list.read(), &[])
                                                == nostrblue_protocol::pinboards::BoardDomainId::General
                                        } else {
                                            tags_list.read().iter().any(|t| t.eq_ignore_ascii_case(canonical))
                                        };
                                        rsx! {
                                            button {
                                                key: "{preset.display_name}",
                                                r#type: "button",
                                                class: if is_selected {
                                                    "px-3 py-1 text-xs font-semibold rounded-full bg-primary text-primary-foreground cursor-pointer transition"
                                                } else {
                                                    "px-3 py-1 text-xs font-medium rounded-full bg-muted text-muted-foreground hover:text-foreground hover:bg-accent cursor-pointer transition"
                                                },
                                                onclick: move |_| {
                                                    let mut next = tags_list.read().clone();
                                                    // Clear other preset canonical tags before applying the chosen one.
                                                    for other in nostrblue_protocol::pinboards::BOARD_DOMAIN_PRESETS.iter() {
                                                        if !other.canonical_tag.is_empty() {
                                                            next.retain(|t| !t.eq_ignore_ascii_case(other.canonical_tag));
                                                        }
                                                    }
                                                    if !canonical.is_empty() {
                                                        next.insert(0, canonical.to_string());
                                                    }
                                                    tags_list.set(next);
                                                },
                                                "{preset.display_name}"
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        ComposerField {
                            label: "Tags".to_string(),
                            helper: Some("Add hashtags to help others discover your board.".to_string()),
                            ComposerTagChips {
                                tags: tags_list,
                                placeholder: "cooking, favorites, inspiration…".to_string(),
                            }
                        }
                    }

                    ComposerCard {
                        div { class: "flex items-center justify-between gap-4",
                            div {
                                label { class: "block text-sm font-semibold text-foreground", "Collaborative Board" }
                                p { class: "text-xs text-muted-foreground mt-0.5",
                                    "Allow anyone to pin content to this board"
                                }
                            }
                            button {
                                r#type: "button",
                                role: "switch",
                                aria_checked: *collaborative.read(),
                                class: if *collaborative.read() {
                                    "relative inline-flex h-6 w-11 items-center rounded-full bg-blue-500 transition cursor-pointer shrink-0"
                                } else {
                                    "relative inline-flex h-6 w-11 items-center rounded-full bg-muted border border-border transition cursor-pointer shrink-0"
                                },
                                onclick: move |_| {
                                    let current = *collaborative.read();
                                    collaborative.set(!current);
                                },
                                span { class: if *collaborative.read() {
                                    "inline-block h-4 w-4 transform rounded-full bg-white shadow-xs transition translate-x-6"
                                } else {
                                    "inline-block h-4 w-4 transform rounded-full bg-foreground/60 shadow-xs transition translate-x-1"
                                } }
                            }
                        }
                    }
                }
            }
        }
    }
}
