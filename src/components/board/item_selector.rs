//! Pin to Board Selector Component
//! Unified §15 modal for saving content (`kind 39067`) to Pinboards (`kind 30067`) or Pin Inbox.
use crate::components::icons::{
    CheckIcon, PinIcon, PlusIcon, SparklesIcon, UsersIcon, XIcon,
};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::Modal;
use crate::stores::nostr_client::HAS_SIGNER;
use crate::stores::pin_boards_store::{
    boards_for_target_reactive, default_domain_for_content_type, fetch_my_pinboards,
    hydrate_user_pins_if_needed, is_cyclic_board_pin, preset_for, publish_pin, publish_pinboard,
    BoardDomainId, PinContentType, PinGeoHint, PinInput, PinReference, Pinboard, PinboardInput,
};
use dioxus::prelude::*;

/// Props for PinToBoardModal
#[derive(Props, Clone, PartialEq)]
pub struct PinToBoardModalProps {
    /// Content type being pinned (for display and domain sorting)
    pub content_type: PinContentType,
    /// The pin reference (what to pin)
    pub reference: PinReference,
    /// Optional title for the pin
    #[props(default)]
    pub title: Option<String>,
    /// Optional preview image URL persisted on the `39067` `image` tag
    #[props(default)]
    pub image: Option<String>,
    /// Optional geographic hint persisted as `location` + `g` tags (Trip Boards)
    #[props(default)]
    pub geo: Option<PinGeoHint>,
    /// Optional domain preset hint (e.g. `Cookbook`, `Trip`, `Moodboard`)
    #[props(default)]
    pub domain_preset: Option<BoardDomainId>,
    /// Optional initial tags on the pin
    #[props(default)]
    pub initial_tags: Vec<String>,
    /// Close handler
    pub on_close: EventHandler<()>,
    /// Optional success callback
    #[props(default)]
    pub on_success: Option<EventHandler<()>>,
}

/// Unified modal for selecting boards, section tags, tasting notes, or Pin Inbox
#[component]
pub fn PinToBoardModal(props: PinToBoardModalProps) -> Element {
    let open = use_signal(|| true);
    let mut boards = use_signal(Vec::<Pinboard>::new);
    let mut loading = use_signal(|| true);
    let mut hydrated_existing = use_signal(|| false);
    let mut error_msg = use_signal(|| None::<String>);
    let mut saving = use_signal(|| false);
    let mut success = use_signal(|| false);
    let mut selected_board_addrs = use_signal(Vec::<String>::new);
    let mut selected_tags = use_signal(|| props.initial_tags.clone());
    let mut pin_note = use_signal(String::new);

    // Inline quick board creator state
    let mut show_inline_create = use_signal(|| false);
    let mut new_board_title = use_signal(String::new);
    let mut new_board_collaborative = use_signal(|| false);
    let mut creating_board = use_signal(|| false);

    let effective_domain = props
        .domain_preset
        .unwrap_or_else(|| default_domain_for_content_type(&props.content_type));
    let domain_preset = preset_for(effective_domain);
    let d_tag = props.reference.d_tag_value();
    let reference_for_cycle = props.reference.clone();

    let d_tag_for_load = d_tag.clone();
    use_effect(move || {
        let d_tag_inner = d_tag_for_load.clone();
        spawn(async move {
            let (_, boards_res) =
                futures::future::join(hydrate_user_pins_if_needed(), fetch_my_pinboards()).await;
            let existing = boards_for_target_reactive(&d_tag_inner);
            selected_board_addrs.set(existing);
            hydrated_existing.set(true);
            match boards_res {
                Ok(mut user_boards) => {
                    // Float boards matching the target's domain preset to the top.
                    user_boards.sort_by_key(|b| {
                        let domain_match = if effective_domain != BoardDomainId::General
                            && b.domain_id() == effective_domain
                        {
                            0u8
                        } else {
                            1u8
                        };
                        (domain_match, std::cmp::Reverse(b.created_at))
                    });
                    boards.set(user_boards);
                }
                Err(e) => {
                    log::error!("Failed to fetch boards: {}", e);
                    error_msg.set(Some(format!("Failed to load boards: {}", e)));
                }
            }
            loading.set(false);
        });
    });

    let content_type = props.content_type.clone();
    let reference = props.reference.clone();
    let title = props.title.clone();
    let image = props.image.clone();
    let geo = props.geo;
    let on_close = props.on_close;
    let on_success = props.on_success;

    let handle_save = use_callback(move |save_to_inbox_only: bool| {
        let selected = if save_to_inbox_only {
            Vec::new()
        } else {
            selected_board_addrs.read().clone()
        };
        // Guard against cyclic nested-board pinning.
        if let PinReference::Coordinate { address, .. } = &reference {
            for board_addr in &selected {
                if is_cyclic_board_pin(board_addr, address) {
                    error_msg.set(Some("A board cannot be pinned inside itself.".to_string()));
                    return;
                }
            }
        }
        let reference = reference.clone();
        let title = title.clone();
        let image = image.clone();
        let note = pin_note.read().clone();
        let tags = selected_tags.read().clone();
        let merge_boards = if save_to_inbox_only {
            false
        } else {
            !*hydrated_existing.read()
        };
        saving.set(true);
        error_msg.set(None);
        spawn(async move {
            let input = PinInput {
                board_addresses: selected,
                merge_boards,
                reference,
                title,
                image,
                geo,
                content: note,
                tags,
            };
            match publish_pin(input).await {
                Ok(_event_id) => {
                    success.set(true);
                    saving.set(false);
                    if let Some(handler) = on_success {
                        handler.call(());
                    }
                    crate::platform::timer::sleep_ms(900).await;
                    on_close.call(());
                }
                Err(e) => {
                    log::error!("Failed to publish pin: {}", e);
                    error_msg.set(Some(format!("Failed to pin: {}", e)));
                    saving.set(false);
                }
            }
        });
    });

    let handle_inline_create_board = move |_| {
        let trimmed = new_board_title.read().trim().to_string();
        if trimmed.is_empty() || *creating_board.read() {
            return;
        }
        let collaborative = *new_board_collaborative.read();
        let mut tags = Vec::new();
        if !domain_preset.canonical_tag.is_empty() {
            tags.push(domain_preset.canonical_tag.to_string());
        }
        let kind_hints: Vec<u16> = domain_preset.kind_hint.into_iter().collect();
        creating_board.set(true);
        error_msg.set(None);
        spawn(async move {
            let input = PinboardInput {
                title: trimmed.clone(),
                description: None,
                image: None,
                tags,
                kind_hints,
                attachments: vec![],
                collaborative,
            };
            match publish_pinboard(input, None).await {
                Ok(naddr) => {
                    if let Some(coord) =
                        nostrblue_protocol::pinboards::canonicalize_coordinate(&naddr)
                    {
                        let mut addrs = selected_board_addrs.read().clone();
                        if !addrs.contains(&coord) {
                            addrs.push(coord);
                            selected_board_addrs.set(addrs);
                        }
                    }
                    if let Ok(mut refreshed) = fetch_my_pinboards().await {
                        refreshed.sort_by_key(|b| {
                            let domain_match = if effective_domain != BoardDomainId::General
                                && b.domain_id() == effective_domain
                            {
                                0u8
                            } else {
                                1u8
                            };
                            (domain_match, std::cmp::Reverse(b.created_at))
                        });
                        boards.set(refreshed);
                    }
                    new_board_title.set(String::new());
                    new_board_collaborative.set(false);
                    show_inline_create.set(false);
                }
                Err(e) => {
                    error_msg.set(Some(format!("Failed to create board: {}", e)));
                }
            }
            creating_board.set(false);
        });
    };

    let type_label = content_type.display_name().to_lowercase();
    let selected_count = selected_board_addrs.read().len();

    rsx! {
        Modal {
            open,
            size: ModalSize::Md,
            class: "bg-background p-5 sm:p-6 mx-4 max-h-[85vh] overflow-hidden flex flex-col".to_string(),
            on_close: Some(EventHandler::new(move |_| {
                props.on_close.call(());
            })),
            // Header
            div { class: "flex justify-between items-start gap-3 mb-4 shrink-0",
                div { class: "min-w-0",
                    DialogTitle { class: "text-lg font-bold flex items-center gap-2",
                        PinIcon { class: "w-5 h-5 text-primary shrink-0".to_string(), filled: true }
                        span { "Save to Board" }
                    }
                    p { class: "text-xs text-muted-foreground mt-0.5 truncate",
                        if let Some(ref t) = props.title {
                            "{t}"
                        } else {
                            "Organize this {type_label} on a pinboard or in your Pin Inbox"
                        }
                    }
                }
                button {
                    r#type: "button",
                    class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition",
                    onclick: move |_| props.on_close.call(()),
                    XIcon { class: "w-4 h-4".to_string() }
                }
            }

            if *success.read() {
                div { class: "p-5 bg-emerald-500/10 border border-emerald-500/20 rounded-xl text-emerald-600 dark:text-emerald-400 text-center space-y-1.5",
                    div { class: "w-10 h-10 rounded-full bg-emerald-500/15 mx-auto flex items-center justify-center",
                        CheckIcon { class: "w-5 h-5".to_string() }
                    }
                    p { class: "font-semibold text-sm", "Saved!" }
                    p { class: "text-xs opacity-80",
                        if selected_count == 0 {
                            "Stored in your Pin Inbox"
                        } else if selected_count == 1 {
                            "Pinned to 1 board"
                        } else {
                            "Pinned to {selected_count} boards"
                        }
                    }
                }
            } else if !*HAS_SIGNER.read() {
                div { class: "text-center py-8 text-muted-foreground text-sm",
                    p { "Sign in to save items to pinboards." }
                }
            } else if *loading.read() {
                div { class: "py-10 flex justify-center",
                    div { class: "w-7 h-7 border-2 border-primary border-t-transparent rounded-full animate-spin" }
                }
            } else {
                div { class: "overflow-y-auto scrollbar-styled flex-1 -mx-1 px-1 space-y-4",
                    // Curator tasting notes
                    div {
                        label { class: "block text-xs font-semibold uppercase tracking-wide text-muted-foreground mb-1.5",
                            "Curator Note (optional)"
                        }
                        textarea {
                            class: "w-full px-3 py-2 border border-border rounded-lg bg-background text-sm resize-none focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                            rows: "2",
                            placeholder: "Add tasting notes, why you saved this, or a tip...",
                            value: "{pin_note}",
                            oninput: move |evt| pin_note.set(evt.value()),
                        }
                    }

                    // Domain section tag chips (e.g. day-1 / food / mains / color)
                    if !domain_preset.section_presets.is_empty() {
                        div {
                            label { class: "block text-xs font-semibold uppercase tracking-wide text-muted-foreground mb-1.5",
                                "Section Tags"
                            }
                            div { class: "flex flex-wrap gap-1.5",
                                for section_tag in domain_preset.section_presets.iter() {
                                    {
                                        let tag_str = (*section_tag).to_string();
                                        let is_active = selected_tags.read().iter().any(|t| t.eq_ignore_ascii_case(&tag_str));
                                        let label = nostrblue_protocol::pinboards::section_label_for_tag(&tag_str)
                                            .unwrap_or_else(|| tag_str.clone());
                                        rsx! {
                                            button {
                                                key: "{tag_str}",
                                                r#type: "button",
                                                class: if is_active {
                                                    "px-2.5 py-1 text-xs font-medium rounded-full bg-primary text-primary-foreground transition cursor-pointer"
                                                } else {
                                                    "px-2.5 py-1 text-xs font-medium rounded-full bg-muted/70 text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer"
                                                },
                                                onclick: move |_| {
                                                    let mut list = selected_tags.read().clone();
                                                    if let Some(pos) = list.iter().position(|t| t.eq_ignore_ascii_case(&tag_str)) {
                                                        list.remove(pos);
                                                    } else {
                                                        list.push(tag_str.clone());
                                                    }
                                                    selected_tags.set(list);
                                                },
                                                "{label}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Inline "+ New Board" quick form
                    if *show_inline_create.read() {
                        div { class: "p-3 rounded-xl border border-primary/30 bg-primary/5 space-y-2.5",
                            div { class: "flex items-center justify-between",
                                span { class: "text-xs font-semibold text-foreground flex items-center gap-1.5",
                                    SparklesIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                                    "New {domain_preset.display_name}"
                                }
                                button {
                                    r#type: "button",
                                    class: "text-xs text-muted-foreground hover:text-foreground",
                                    onclick: move |_| show_inline_create.set(false),
                                    "Cancel"
                                }
                            }
                            input {
                                class: "w-full px-3 py-1.5 text-sm border border-border rounded-lg bg-background focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                                r#type: "text",
                                placeholder: "Board title...",
                                value: "{new_board_title}",
                                oninput: move |evt| new_board_title.set(evt.value()),
                            }
                            div { class: "flex items-center justify-between gap-2",
                                label { class: "inline-flex items-center gap-2 text-xs text-muted-foreground cursor-pointer select-none",
                                    input {
                                        r#type: "checkbox",
                                        checked: *new_board_collaborative.read(),
                                        onchange: move |evt| new_board_collaborative.set(evt.checked()),
                                    }
                                    UsersIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Collaborative (anyone can pin)"
                                }
                                button {
                                    r#type: "button",
                                    class: "px-3 py-1.5 text-xs font-semibold rounded-lg bg-primary text-primary-foreground hover:bg-primary/90 disabled:opacity-50",
                                    disabled: *creating_board.read() || new_board_title.read().trim().is_empty(),
                                    onclick: handle_inline_create_board,
                                    if *creating_board.read() { "Creating..." } else { "Create & Select" }
                                }
                            }
                        }
                    }

                    // Board list
                    div {
                        div { class: "flex items-center justify-between mb-2",
                            label { class: "text-xs font-semibold uppercase tracking-wide text-muted-foreground",
                                "Your Boards"
                            }
                            if !*show_inline_create.read() {
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1 text-xs font-semibold text-primary hover:underline cursor-pointer",
                                    onclick: move |_| show_inline_create.set(true),
                                    PlusIcon { class: "w-3.5 h-3.5".to_string() }
                                    "New Board"
                                }
                            }
                        }

                        if boards.read().is_empty() {
                            div { class: "text-center py-5 px-3 rounded-xl border border-dashed border-border text-muted-foreground text-xs space-y-1",
                                p { class: "font-medium text-foreground", "No boards yet" }
                                p { "Create a board above or save directly to your Pin Inbox." }
                            }
                        } else {
                            div { class: "space-y-1.5",
                                for board in boards.read().iter() {
                                    {
                                        let is_self_cycle = match &reference_for_cycle {
                                            PinReference::Coordinate { address, .. } => {
                                                is_cyclic_board_pin(&board.a_tag, address)
                                            }
                                            _ => false,
                                        };
                                        let is_domain_match = effective_domain != BoardDomainId::General
                                            && board.domain_id() == effective_domain;
                                        rsx! {
                                            BoardOption {
                                                key: "{board.a_tag}",
                                                board: board.clone(),
                                                is_selected: selected_board_addrs.read().contains(&board.a_tag),
                                                is_recommended: is_domain_match,
                                                disabled: is_self_cycle,
                                                on_toggle: move |a_tag: String| {
                                                    let mut addrs = selected_board_addrs.read().clone();
                                                    if addrs.contains(&a_tag) {
                                                        addrs.retain(|a| a != &a_tag);
                                                    } else {
                                                        addrs.push(a_tag);
                                                    }
                                                    selected_board_addrs.set(addrs);
                                                },
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                if let Some(err) = error_msg.read().as_ref() {
                    div { class: "mt-3 text-destructive text-xs font-medium", "{err}" }
                }

                // Footer actions
                div { class: "mt-4 pt-3 border-t border-border/70 flex flex-wrap gap-2 justify-between items-center shrink-0",
                    button {
                        r#type: "button",
                        class: "px-3 py-1.5 text-xs font-medium rounded-lg border border-border text-muted-foreground hover:text-foreground hover:bg-accent transition disabled:opacity-50 cursor-pointer",
                        disabled: *saving.read(),
                        onclick: move |_| handle_save.call(true),
                        "Save to Pin Inbox"
                    }
                    div { class: "flex items-center gap-2",
                        button {
                            r#type: "button",
                            class: "px-3 py-1.5 text-sm text-muted-foreground hover:text-foreground transition cursor-pointer",
                            disabled: *saving.read(),
                            onclick: move |_| props.on_close.call(()),
                            "Cancel"
                        }
                        button {
                            r#type: "button",
                            class: "px-4 py-1.5 text-sm font-semibold bg-primary hover:bg-primary/90 text-primary-foreground rounded-lg disabled:opacity-50 disabled:cursor-not-allowed flex items-center gap-2 transition cursor-pointer",
                            disabled: *saving.read(),
                            onclick: move |_| handle_save.call(false),
                            if *saving.read() {
                                span { class: "inline-block w-3.5 h-3.5 border-2 border-current border-t-transparent rounded-full animate-spin" }
                                "Saving..."
                            } else if selected_count == 0 {
                                "Pin to Inbox"
                            } else if selected_count == 1 {
                                "Save to 1 Board"
                            } else {
                                "Save to {selected_count} Boards"
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Board option row component (checkbox style)
#[component]
fn BoardOption(
    board: Pinboard,
    is_selected: bool,
    #[props(default = false)] is_recommended: bool,
    #[props(default = false)] disabled: bool,
    on_toggle: EventHandler<String>,
) -> Element {
    let a_tag = board.a_tag.clone();
    let domain = preset_for(board.domain_id());
    rsx! {
        button {
            r#type: "button",
            disabled,
            class: if disabled {
                "w-full p-2.5 rounded-xl border border-border/50 bg-muted/30 opacity-50 text-left cursor-not-allowed"
            } else if is_selected {
                "w-full p-2.5 rounded-xl border-2 border-primary bg-primary/5 text-left transition cursor-pointer"
            } else {
                "w-full p-2.5 rounded-xl border border-border hover:border-primary/40 hover:bg-accent/50 text-left transition cursor-pointer"
            },
            onclick: move |_| {
                if !disabled {
                    on_toggle.call(a_tag.clone());
                }
            },
            div { class: "flex items-center gap-3",
                div {
                    class: if is_selected {
                        "w-5 h-5 rounded-md border-2 border-primary bg-primary flex items-center justify-center shrink-0"
                    } else {
                        "w-5 h-5 rounded-md border-2 border-muted-foreground/50 shrink-0"
                    },
                    if is_selected {
                        CheckIcon { class: "w-3 h-3 text-primary-foreground".to_string() }
                    }
                }
                div { class: "w-9 h-9 rounded-lg overflow-hidden bg-muted shrink-0",
                    if let Some(ref img) = board.image {
                        img {
                            src: "{img}",
                            alt: "{board.title}",
                            class: "w-full h-full object-cover",
                        }
                    } else {
                        div { class: "w-full h-full flex items-center justify-center text-muted-foreground bg-gradient-to-br from-primary/15 to-muted",
                            PinIcon { class: "w-4 h-4".to_string(), filled: false }
                        }
                    }
                }
                div { class: "flex-1 min-w-0",
                    div { class: "flex items-center gap-1.5 min-w-0",
                        span { class: "font-medium text-sm truncate", "{board.display_title()}" }
                        if board.collaborative {
                            span { class: "px-1.5 py-0.5 text-[10px] font-medium rounded-full bg-blue-500/10 text-blue-600 dark:text-blue-400 shrink-0",
                                "Collab"
                            }
                        }
                        if is_recommended && board.domain_id() != BoardDomainId::General {
                            span { class: "px-1.5 py-0.5 text-[10px] font-medium rounded-full bg-primary/10 text-primary shrink-0",
                                "{domain.display_name}"
                            }
                        }
                    }
                    if !board.tags.is_empty() {
                        div { class: "text-[11px] text-muted-foreground flex items-center gap-1.5 mt-0.5 truncate",
                            for tag in board.tags.iter().take(3) {
                                span { "#{tag}" }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// Simple "Pin to Board" button that opens the modal
#[derive(Props, Clone, PartialEq)]
pub struct PinToBoardButtonProps {
    /// Content type being pinned
    pub content_type: PinContentType,
    /// The pin reference
    pub reference: PinReference,
    /// Optional title for the pin
    #[props(default)]
    pub title: Option<String>,
    /// Optional image URL
    #[props(default)]
    pub image: Option<String>,
    /// Optional geo hint
    #[props(default)]
    pub geo: Option<PinGeoHint>,
    /// Optional domain preset
    #[props(default)]
    pub domain_preset: Option<BoardDomainId>,
    /// Optional custom class
    #[props(default)]
    pub class: Option<String>,
    /// Optional custom label
    #[props(default)]
    pub label: Option<String>,
    /// Show as icon-only button
    #[props(default)]
    pub icon_only: bool,
}

#[component]
pub fn PinToBoardButton(props: PinToBoardButtonProps) -> Element {
    let mut show_modal = use_signal(|| false);
    if !*HAS_SIGNER.read() {
        return rsx! {};
    }
    let base_class = props.class.clone().unwrap_or_else(|| {
        if props.icon_only {
            "p-2 rounded-lg hover:bg-muted transition text-muted-foreground hover:text-foreground"
                .to_string()
        } else {
            "flex items-center gap-1.5 px-3 py-1.5 text-sm rounded-lg hover:bg-muted transition text-muted-foreground hover:text-foreground"
                .to_string()
        }
    });
    rsx! {
        button {
            r#type: "button",
            class: "{base_class}",
            onclick: move |e: MouseEvent| {
                e.stop_propagation();
                show_modal.set(true);
            },
            title: "Save to Board",
            PinIcon {
                class: if props.icon_only { "w-5 h-5".to_string() } else { "w-4 h-4".to_string() },
                filled: false,
            }
            if !props.icon_only {
                span { {props.label.clone().unwrap_or_else(|| "Pin".to_string())} }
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
                on_close: move |_| show_modal.set(false),
            }
        }
    }
}

/// Compact pin button for content cards
#[component]
pub fn PinButton(
    content_type: PinContentType,
    reference: PinReference,
    #[props(default)] title: Option<String>,
) -> Element {
    rsx! {
        PinToBoardButton {
            content_type,
            reference,
            title,
            icon_only: true,
        }
    }
}
