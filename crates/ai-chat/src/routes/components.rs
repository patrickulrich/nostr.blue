use super::*;

#[component]
pub(super) fn PpqTogglePill(
    label: &'static str,
    active: bool,
    disabled: bool,
    on_toggle: EventHandler<MouseEvent>,
    children: Element,
) -> Element {
    rsx! {
        button {
            r#type: "button",
            disabled,
            class: if active {
                "inline-flex items-center gap-1 rounded-full bg-primary/15 border border-primary/40 px-2.5 py-1 text-[11px] font-semibold text-primary transition cursor-pointer disabled:opacity-50"
            } else {
                "inline-flex items-center gap-1 rounded-full border border-border bg-card px-2.5 py-1 text-[11px] font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer disabled:opacity-50"
            },
            onclick: move |evt| on_toggle.call(evt),
            {children}
            "{label}"
        }
    }
}

#[component]
pub(super) fn ConversationRailBody(
    conversation_items: Vec<PersistedConversation>,
    mut active_conversation_id: Signal<Option<String>>,
    mut thread_search: Signal<String>,
    mut editing_conversation_id: Signal<Option<String>>,
    mut editing_conversation_title: Signal<String>,
    mut confirm_delete_conversation_id: Signal<Option<String>>,
    mut conversations: Signal<Vec<PersistedConversation>>,
    persisted_messages: Memo<Vec<PersistedChatMessage>>,
    mut pending_mcp_approval: Signal<Option<PendingMcpApproval>>,
    mut messages: Signal<Vec<DisplayMessage>>,
    mut input: Signal<String>,
    mut pending_images: Signal<Vec<ChatImage>>,
    mut compose_notice: Signal<Option<String>>,
    mut error: Signal<Option<String>>,
    mut persisted_messages_dirty: Signal<bool>,
    mut show_conversation_sheet: Signal<bool>,
    mut cancel_handle: Signal<Option<StreamCancelHandle>>,
) -> Element {
    let query = thread_search.read().trim().to_ascii_lowercase();
    let filtered: Vec<PersistedConversation> = conversation_items
        .into_iter()
        .filter(|c| {
            if query.is_empty() {
                return true;
            }
            c.title.to_ascii_lowercase().contains(&query)
                || conversation_preview(c).to_ascii_lowercase().contains(&query)
        })
        .collect();
    let now_ms = platform::timestamp::now_millis();
    let mut last_group = "";

    rsx! {
        div { class: "p-2.5 border-b border-border/60 shrink-0",
            div { class: "relative",
                SearchIcon { class: "w-3.5 h-3.5 text-muted-foreground absolute left-2.5 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                input {
                    r#type: "search",
                    placeholder: "Search threads...",
                    class: "w-full rounded-xl border border-border bg-background pl-8 pr-2.5 py-1.5 text-xs text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-1 focus:ring-primary",
                    value: "{thread_search}",
                    oninput: move |evt| thread_search.set(evt.value()),
                }
            }
        }
        div { class: "flex-1 overflow-y-auto scrollbar-minimal px-2.5 py-2 space-y-1.5",
            if filtered.is_empty() {
                p { class: "px-2 py-4 text-center text-xs text-muted-foreground",
                    if query.is_empty() {
                        "No saved conversations yet."
                    } else {
                        "No matching conversations."
                    }
                }
            } else {
                for conversation in filtered.iter() {
                    {
                        let group = conversation_group_label(conversation.updated_at_ms, now_ms);
                        let show_group_header = group != last_group;
                        last_group = group;
                        let is_active = active_conversation_id.read().as_deref()
                            == Some(conversation.id.as_str());
                        let is_editing = editing_conversation_id.read().as_deref()
                            == Some(conversation.id.as_str());
                        let confirm_delete = confirm_delete_conversation_id.read().as_deref()
                            == Some(conversation.id.as_str());
                        let preview = conversation_preview(conversation);
                        let timestamp = format_relative_timestamp(conversation.updated_at_ms);
                        let select_id = conversation.id.clone();
                        let rename_kd_id = conversation.id.clone();
                        let rename_blur_id = conversation.id.clone();
                        let begin_rename_id = conversation.id.clone();
                        let begin_delete_id = conversation.id.clone();
                        let delete_id = conversation.id.clone();
                        let conv_title = conversation.title.clone();
                        let conv_messages = conversation.messages.clone();

                        rsx! {
                            div { key: "{conversation.id}",
                                if show_group_header {
                                    p { class: "px-2 pt-2 pb-1 text-[10px] font-semibold uppercase tracking-wider text-muted-foreground",
                                        "{group}"
                                    }
                                }
                                div {
                                    class: if is_active {
                                        "rounded-xl border border-primary/30 bg-primary/8 p-2.5 transition"
                                    } else {
                                        "rounded-xl border border-transparent hover:border-border hover:bg-accent/50 p-2.5 transition"
                                    },
                                    div { class: "flex items-start gap-2",
                                        button {
                                            r#type: "button",
                                            class: "min-w-0 flex-1 text-left cursor-pointer",
                                            onclick: move |_| {
                                                if let Some(h) = cancel_handle.write().take() {
                                                    h.cancel();
                                                }
                                                let merged = merged_conversations_snapshot(
                                                    &conversations.read(),
                                                    active_conversation_id.read().as_deref(),
                                                    &persisted_messages.read(),
                                                );
                                                let next_msgs: Vec<DisplayMessage> = conv_messages
                                                    .iter()
                                                    .cloned()
                                                    .map(display_message_from_persisted)
                                                    .collect();
                                                conversations.set(merged);
                                                active_conversation_id.set(Some(select_id.clone()));
                                                if let Some(approval) = pending_mcp_approval.write().take() {
                                                    approval.resolve(false);
                                                }
                                                messages.set(next_msgs);
                                                input.set(String::new());
                                                pending_images.set(Vec::new());
                                                compose_notice.set(None);
                                                error.set(None);
                                                persisted_messages_dirty.set(true);
                                                show_conversation_sheet.set(false);
                                                confirm_delete_conversation_id.set(None);
                                                editing_conversation_id.set(None);
                                                editing_conversation_title.set(String::new());
                                            },
                                            if is_editing {
                                                input {
                                                    class: "w-full rounded-lg border border-border bg-background px-2 py-1 text-xs font-medium text-foreground focus:outline-hidden",
                                                    value: "{editing_conversation_title}",
                                                    oninput: move |evt| editing_conversation_title.set(evt.value()),
                                                    onkeydown: move |evt| {
                                                        if evt.key() == Key::Enter {
                                                            evt.prevent_default();
                                                            rename_conversation(
                                                                conversations,
                                                                &rename_kd_id,
                                                                editing_conversation_title.read().as_str(),
                                                            );
                                                            editing_conversation_id.set(None);
                                                            editing_conversation_title.set(String::new());
                                                            persisted_messages_dirty.set(true);
                                                        } else if evt.key() == Key::Escape {
                                                            editing_conversation_id.set(None);
                                                            editing_conversation_title.set(String::new());
                                                        }
                                                    },
                                                    onblur: move |_| {
                                                        rename_conversation(
                                                            conversations,
                                                            &rename_blur_id,
                                                            editing_conversation_title.read().as_str(),
                                                        );
                                                        editing_conversation_id.set(None);
                                                        editing_conversation_title.set(String::new());
                                                        persisted_messages_dirty.set(true);
                                                    },
                                                }
                                            } else {
                                                p { class: "truncate text-xs font-semibold text-foreground",
                                                    "{conversation.title}"
                                                }
                                                p { class: "mt-0.5 line-clamp-1 text-[11px] text-muted-foreground",
                                                    "{preview}"
                                                }
                                                p { class: "mt-1 text-[10px] text-muted-foreground/80",
                                                    "{timestamp}"
                                                }
                                            }
                                        }
                                        div { class: "flex shrink-0 items-center gap-0.5",
                                            button {
                                                r#type: "button",
                                                title: "Rename",
                                                aria_label: "Rename conversation",
                                                class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                                onclick: move |_| {
                                                    editing_conversation_id.set(Some(begin_rename_id.clone()));
                                                    editing_conversation_title.set(conv_title.clone());
                                                    confirm_delete_conversation_id.set(None);
                                                },
                                                EditIcon { class: "w-3.5 h-3.5".to_string() }
                                            }
                                            button {
                                                r#type: "button",
                                                title: "Delete",
                                                aria_label: "Delete conversation",
                                                class: "p-1.5 rounded-lg text-muted-foreground hover:text-destructive hover:bg-destructive/10 transition cursor-pointer",
                                                onclick: move |_| {
                                                    confirm_delete_conversation_id.set(Some(begin_delete_id.clone()));
                                                    editing_conversation_id.set(None);
                                                    editing_conversation_title.set(String::new());
                                                },
                                                TrashIcon { class: "w-3.5 h-3.5".to_string() }
                                            }
                                        }
                                    }
                                    if confirm_delete {
                                        div { class: "mt-2 flex items-center justify-between gap-2 rounded-lg border border-destructive/30 bg-destructive/10 px-2.5 py-1.5 text-[11px] text-destructive",
                                            span { "Delete thread?" }
                                            div { class: "flex items-center gap-1.5",
                                                button {
                                                    r#type: "button",
                                                    class: "rounded-md bg-destructive px-2 py-0.5 font-semibold text-destructive-foreground cursor-pointer",
                                                    onclick: move |_| {
                                                        let (next_convs, next_active, next_msgs) = delete_conversation_state(
                                                            &merged_conversations_snapshot(
                                                                &conversations.read(),
                                                                active_conversation_id.read().as_deref(),
                                                                &persisted_messages.read(),
                                                            ),
                                                            &delete_id,
                                                        );
                                                        conversations.set(next_convs);
                                                        active_conversation_id.set(next_active);
                                                        if let Some(approval) = pending_mcp_approval.write().take() {
                                                            approval.resolve(false);
                                                        }
                                                        messages.set(next_msgs);
                                                        input.set(String::new());
                                                        pending_images.set(Vec::new());
                                                        compose_notice.set(None);
                                                        error.set(None);
                                                        confirm_delete_conversation_id.set(None);
                                                        editing_conversation_id.set(None);
                                                        editing_conversation_title.set(String::new());
                                                        persisted_messages_dirty.set(true);
                                                    },
                                                    "Delete"
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: "rounded-md border border-border bg-background px-2 py-0.5 text-foreground cursor-pointer",
                                                    onclick: move |_| confirm_delete_conversation_id.set(None),
                                                    {tr("common.cancel")}
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
pub(super) fn ModelPickerModal(
    mut open: Signal<bool>,
    models: Vec<ChatModel>,
    selected_model_id: String,
    pinned_ids: Vec<String>,
    provider_name: String,
    on_select: EventHandler<String>,
    on_toggle_pin: EventHandler<String>,
) -> Element {
    let mut query = use_signal(String::new);
    let mut tab = use_signal(|| ModelFilterTab::All);

    let q = query.read().trim().to_ascii_lowercase();
    let cur_tab = *tab.read();
    let matches_filter = |m: &ChatModel| -> bool {
        let tab_ok = match cur_tab {
            ModelFilterTab::All => true,
            ModelFilterTab::Chat => m.kind == ChatModelKind::Chat,
            ModelFilterTab::Reasoning => m.supports_reasoning,
            ModelFilterTab::Vision => m.supports_image_input,
            ModelFilterTab::Image => m.kind == ChatModelKind::Image,
        };
        if !tab_ok {
            return false;
        }
        if q.is_empty() {
            return true;
        }
        m.name.to_ascii_lowercase().contains(&q)
            || m.id.to_ascii_lowercase().contains(&q)
            || m.description.to_ascii_lowercase().contains(&q)
    };

    let filtered: Vec<&ChatModel> = models.iter().filter(|m| matches_filter(m)).collect();
    let pinned_models: Vec<&ChatModel> = filtered
        .iter()
        .copied()
        .filter(|m| pinned_ids.contains(&m.id))
        .collect();
    let other_models: Vec<&ChatModel> = filtered
        .iter()
        .copied()
        .filter(|m| !pinned_ids.contains(&m.id))
        .collect();

    let on_close_picker = use_callback(move |()| open.set(false));

    rsx! {
        Modal {
            open,
            on_close: Some(on_close_picker),
            class: "relative w-full max-w-2xl p-0 overflow-hidden flex flex-col max-h-[82vh]".to_string(),
            div { class: "p-4 border-b border-border space-y-3 shrink-0",
                div { class: "flex items-center justify-between gap-2",
                    div {
                        DialogTitle { class: "text-base font-bold", "Choose Model" }
                        DialogDescription { class: "text-xs text-muted-foreground",
                            "{provider_name} · {models.len()} model(s) available"
                        }
                    }
                    button {
                        r#type: "button",
                        aria_label: "{tr(\"common.close\")}",
                        class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent cursor-pointer",
                        onclick: move |_| open.set(false),
                        XIcon { class: "w-4 h-4".to_string() }
                    }
                }
                div { class: "relative",
                    SearchIcon { class: "w-4 h-4 text-muted-foreground absolute left-3 top-1/2 -translate-y-1/2 pointer-events-none".to_string() }
                    input {
                        r#type: "search",
                        placeholder: "Search by name, provider, or ID...",
                        class: "w-full rounded-xl border border-border bg-background pl-9 pr-3 py-2 text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-primary/30",
                        value: "{query}",
                        oninput: move |evt| query.set(evt.value()),
                    }
                }
                div { class: "flex flex-wrap gap-1.5",
                    for (filter_tab, label) in [
                        (ModelFilterTab::All, "All"),
                        (ModelFilterTab::Chat, "Chat"),
                        (ModelFilterTab::Reasoning, "Reasoning"),
                        (ModelFilterTab::Vision, "Vision"),
                        (ModelFilterTab::Image, "Image Gen"),
                    ] {
                        button {
                            key: "{label}",
                            r#type: "button",
                            class: if cur_tab == filter_tab {
                                "rounded-full bg-primary px-3 py-1 text-xs font-semibold text-primary-foreground cursor-pointer"
                            } else {
                                "rounded-full border border-border bg-card px-3 py-1 text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent cursor-pointer"
                            },
                            onclick: move |_| tab.set(filter_tab),
                            "{label}"
                        }
                    }
                }
            }

            div { class: "flex-1 overflow-y-auto scrollbar-minimal p-3 space-y-4",
                if !pinned_models.is_empty() {
                    div { class: "space-y-1.5",
                        p { class: "px-2 text-[11px] font-semibold uppercase tracking-wide text-muted-foreground",
                            "Pinned Favorites"
                        }
                        for model in pinned_models.iter() {
                            ModelPickerRow {
                                key: "pin-{model.id}",
                                model: (*model).clone(),
                                is_selected: model.id == selected_model_id,
                                is_pinned: true,
                                on_select,
                                on_toggle_pin,
                            }
                        }
                    }
                }
                if other_models.is_empty() && pinned_models.is_empty() {
                    p { class: "py-10 text-center text-sm text-muted-foreground",
                        "No models match your search."
                    }
                } else {
                    div { class: "space-y-1.5",
                        if !pinned_models.is_empty() {
                            p { class: "px-2 text-[11px] font-semibold uppercase tracking-wide text-muted-foreground",
                                "All Models"
                            }
                        }
                        for model in other_models.iter() {
                            ModelPickerRow {
                                key: "mod-{model.id}",
                                model: (*model).clone(),
                                is_selected: model.id == selected_model_id,
                                is_pinned: false,
                                on_select,
                                on_toggle_pin,
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
pub(super) fn ModelPickerRow(
    model: ChatModel,
    is_selected: bool,
    is_pinned: bool,
    on_select: EventHandler<String>,
    on_toggle_pin: EventHandler<String>,
) -> Element {
    let price_badge = model.formatted_price_badge();
    let ctx_badge = model.formatted_context_badge();
    let id_for_select = model.id.clone();
    let id_for_pin = model.id.clone();

    rsx! {
        div {
            class: if is_selected {
                "flex items-center gap-2 rounded-xl border border-primary/40 bg-primary/8 px-3 py-2.5"
            } else {
                "flex items-center gap-2 rounded-xl border border-border/60 bg-card/60 hover:bg-accent/60 px-3 py-2.5 transition"
            },
            button {
                r#type: "button",
                class: "min-w-0 flex-1 text-left cursor-pointer space-y-1",
                onclick: move |_| on_select.call(id_for_select.clone()),
                div { class: "flex items-center gap-2 flex-wrap",
                    span { class: "text-sm font-semibold text-foreground truncate", "{model.name}" }
                    if is_selected {
                        span { class: "rounded-full bg-primary/15 px-2 py-0.5 text-[10px] font-semibold text-primary", "Active" }
                    }
                    if model.kind == ChatModelKind::Image {
                        span { class: "inline-flex items-center gap-1 rounded-full bg-purple-500/15 px-2 py-0.5 text-[10px] font-semibold text-purple-600 dark:text-purple-300",
                            ImageAltIcon { class: "w-3 h-3".to_string() }
                            "Image Gen"
                        }
                    }
                    if model.supports_reasoning {
                        span { class: "rounded-full bg-amber-500/15 px-2 py-0.5 text-[10px] font-semibold text-amber-700 dark:text-amber-300",
                            "Reasoning"
                        }
                    }
                    if model.supports_image_input {
                        span { class: "rounded-full bg-blue-500/15 px-2 py-0.5 text-[10px] font-semibold text-blue-600 dark:text-blue-300",
                            "Vision"
                        }
                    }
                }
                div { class: "flex items-center gap-2 flex-wrap text-[11px] text-muted-foreground",
                    span { class: "font-mono truncate max-w-[240px]", "{model.id}" }
                    if let Some(ctx) = ctx_badge {
                        span { "· {ctx}" }
                    }
                    if let Some(price) = price_badge {
                        span { class: "font-medium text-foreground/80", "· {price}" }
                    }
                }
            }
            button {
                r#type: "button",
                title: if is_pinned { "Unpin model" } else { "Pin favorite model" },
                aria_label: if is_pinned { "Unpin model" } else { "Pin favorite model" },
                class: "p-1.5 rounded-lg text-muted-foreground hover:text-amber-500 hover:bg-accent transition cursor-pointer shrink-0",
                onclick: move |_| on_toggle_pin.call(id_for_pin.clone()),
                if is_pinned {
                    StarFilledIcon { class: "w-4 h-4 text-amber-500".to_string() }
                } else {
                    StarIcon { class: "w-4 h-4".to_string() }
                }
            }
        }
    }
}

#[component]
pub(super) fn PinnedContextCard(
    context: PersistedAiContext,
    show_chips: bool,
    disabled: bool,
    on_pick_prompt: EventHandler<String>,
) -> Element {
    let mut expanded = use_signal(|| false);
    rsx! {
        div { class: "rounded-2xl border border-primary/25 bg-card p-4 space-y-2.5 shadow-xs",
            div { class: "flex items-center justify-between gap-2",
                span { class: "inline-flex items-center gap-1.5 rounded-full bg-primary/10 px-2.5 py-0.5 text-[11px] font-semibold text-primary",
                    SparklesIcon { class: "w-3 h-3".to_string() }
                    "Attached {context.kind}"
                }
                if let Some(ref sub) = context.subtitle {
                    span { class: "text-xs text-muted-foreground truncate", "{sub}" }
                }
            }
            h3 { class: "text-sm font-semibold text-foreground", "{context.title}" }
            if !context.excerpt.trim().is_empty() {
                p {
                    class: if *expanded.read() {
                        "text-xs text-muted-foreground whitespace-pre-wrap break-words leading-relaxed"
                    } else {
                        "text-xs text-muted-foreground whitespace-pre-wrap break-words leading-relaxed line-clamp-3"
                    },
                    "{context.excerpt}"
                }
                if context.excerpt.len() > 180 {
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-1 text-xs font-medium text-primary hover:underline cursor-pointer",
                        onclick: move |_| {
                            let next = !*expanded.read();
                            expanded.set(next);
                        },
                        if *expanded.read() {
                            "Collapse excerpt"
                            ChevronUpIcon { class: "w-3.5 h-3.5".to_string() }
                        } else {
                            "Expand excerpt"
                            ChevronDownIcon { class: "w-3.5 h-3.5".to_string() }
                        }
                    }
                }
            }
            if show_chips && !context.suggested_prompts.is_empty() {
                div { class: "flex flex-wrap gap-2 pt-1",
                    for (label, prompt) in context.suggested_prompts.iter() {
                        {
                            let prompt_val = prompt.clone();
                            rsx! {
                                button {
                                    key: "{label}",
                                    r#type: "button",
                                    disabled,
                                    class: "rounded-full border border-border bg-background px-3 py-1.5 text-xs font-medium text-foreground hover:border-primary/40 hover:bg-primary/5 transition cursor-pointer disabled:opacity-50",
                                    onclick: move |_| on_pick_prompt.call(prompt_val.clone()),
                                    "{label}"
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
pub(super) fn StreamingBubble(
    streaming_text: Signal<String>,
    streaming_reasoning: Signal<String>,
    streaming_tool_status: Signal<Option<String>>,
) -> Element {
    let text = streaming_text.read().clone();
    let reasoning = streaming_reasoning.read().clone();
    let tool_status = streaming_tool_status.read().clone();

    rsx! {
        div { class: "flex min-w-0 justify-start",
            div { class: "max-w-4xl w-full min-w-0 overflow-hidden rounded-2xl border border-border bg-card px-4 py-3 text-sm text-foreground shadow-sm space-y-2.5",
                if !reasoning.is_empty() {
                    div { class: "rounded-xl border border-border/60 bg-muted/50 px-3 py-2 text-xs text-muted-foreground whitespace-pre-wrap break-words",
                        p { class: "font-semibold text-[11px] uppercase tracking-wide mb-1 flex items-center gap-1.5",
                            span { class: "w-1.5 h-1.5 rounded-full bg-amber-500 animate-pulse" }
                            "Thinking"
                        }
                        "{reasoning}"
                    }
                }
                if let Some(status) = tool_status {
                    div { class: "inline-flex items-center gap-2 rounded-full bg-primary/10 px-3 py-1 text-xs font-medium text-primary",
                        span { class: "w-2 h-2 rounded-full bg-primary animate-pulse" }
                        "{status}"
                    }
                }
                if text.is_empty() {
                    div { class: "flex items-center gap-2 text-sm text-muted-foreground",
                        span { class: "w-2 h-2 rounded-full bg-primary animate-pulse" }
                        "Thinking..."
                    }
                } else {
                    AiMarkdownContent {
                        content: text,
                        root_id: "ai-chat-streaming-md".to_string(),
                    }
                }
            }
        }
    }
}

#[cfg(not(feature = "direct_digital_payments"))]
#[component]
pub(super) fn PpqSetupGate(
    loading: Signal<bool>,
    on_create_account: EventHandler<MouseEvent>,
    on_import_account: EventHandler<PpqAccountState>,
) -> Element {
    let _ = (loading, on_create_account);
    rsx! {
        div { class: "flex-1 flex items-center justify-center p-6",
            div { class: "max-w-md w-full rounded-2xl border border-border bg-card p-8 text-center shadow-sm",
                div { class: "mx-auto mb-4 flex h-14 w-14 items-center justify-center rounded-2xl bg-primary/10 text-primary",
                    SparklesIcon { class: "w-7 h-7".to_string() }
                }
                h2 { class: "text-2xl font-semibold", "Connect PPQ to Use AI Chat" }
                p { class: "mt-2 text-sm text-muted-foreground",
                    "Import an existing PPQ Credit ID below, or open AI settings to switch to your own provider."
                }
                div { class: "mt-5 space-y-4",
                    PpqImportForm {
                        replace_mode: false,
                        on_imported: move |account: PpqAccountState| {
                            on_import_account.call(account);
                        },
                    }
                    button {
                        r#type: "button",
                        class: "rounded-lg border border-border px-4 py-2 text-sm transition hover:bg-accent cursor-pointer",
                        onclick: move |_| {
                            navigator().push(crate::route_paths::settings_ai());
                        },
                        "Use Custom Provider"
                    }
                }
            }
        }
    }
}

#[cfg(feature = "direct_digital_payments")]
#[component]
pub(super) fn PpqSetupGate(
    loading: Signal<bool>,
    on_create_account: EventHandler<MouseEvent>,
    on_import_account: EventHandler<PpqAccountState>,
) -> Element {
    let mut show_import = use_signal(|| false);

    rsx! {
        div { class: "flex-1 flex items-center justify-center p-6",
            div { class: "max-w-md w-full rounded-2xl border border-border bg-card p-8 text-center shadow-sm",
                div { class: "mx-auto mb-4 flex h-14 w-14 items-center justify-center rounded-2xl bg-primary/10 text-primary",
                    SparklesIcon { class: "w-7 h-7".to_string() }
                }
                h2 { class: "text-2xl font-semibold", "Set Up PPQ to Use AI Chat" }
                p { class: "mt-2 text-sm text-muted-foreground",
                    "PPQ is the default built-in AI provider. Create a PPQ account here, import an existing Credit ID, or open AI settings to switch to your own provider."
                }
                if *show_import.read() {
                    div { class: "mt-5 space-y-4",
                        PpqImportForm {
                            replace_mode: false,
                            on_imported: move |account: PpqAccountState| {
                                on_import_account.call(account);
                            },
                        }
                        button {
                            r#type: "button",
                            class: "text-sm text-muted-foreground underline transition hover:text-foreground disabled:opacity-60 cursor-pointer",
                            disabled: *loading.read(),
                            onclick: move |_| show_import.set(false),
                            "Back to account creation"
                        }
                    }
                } else {
                    div { class: "mt-5 flex flex-col gap-3 sm:flex-row sm:justify-center",
                        button {
                            r#type: "button",
                            class: "rounded-lg bg-primary px-4 py-2 text-sm font-medium text-primary-foreground transition hover:bg-primary/90 disabled:opacity-60 cursor-pointer",
                            disabled: *loading.read(),
                            onclick: move |evt| on_create_account.call(evt),
                            if *loading.read() { "Creating PPQ Account..." } else { "Create PPQ Account" }
                        }
                        button {
                            r#type: "button",
                            class: "rounded-lg border border-border px-4 py-2 text-sm transition hover:bg-accent cursor-pointer",
                            onclick: move |_| {
                                navigator().push(crate::route_paths::settings_ai());
                            },
                            "Use Custom Provider"
                        }
                    }
                    button {
                        r#type: "button",
                        class: "mt-3 text-sm text-muted-foreground underline transition hover:text-foreground cursor-pointer",
                        onclick: move |_| show_import.set(true),
                        "Already have a PPQ Credit ID? Import it"
                    }
                }
            }
        }
    }
}

#[cfg(not(feature = "direct_digital_payments"))]
#[component]
pub(super) fn RoutstrSetupGate(
    base_url: Option<String>,
    on_key_received: EventHandler<String>,
) -> Element {
    let _ = (base_url, on_key_received);
    rsx! {
        div { class: "flex-1 flex items-center justify-center p-6",
            div { class: "max-w-md w-full rounded-2xl border border-border bg-card p-8 text-center shadow-sm",
                div { class: "mx-auto mb-4 flex h-14 w-14 items-center justify-center rounded-2xl bg-primary/10 text-primary",
                    SparklesIcon { class: "w-7 h-7".to_string() }
                }
                h2 { class: "text-2xl font-semibold", "Connect Routstr" }
                p { class: "mt-2 text-sm text-muted-foreground",
                    "Bring your own Routstr API key in AI Settings to start chatting with Routstr models."
                }
                div { class: "mt-5",
                    button {
                        r#type: "button",
                        class: "rounded-lg bg-primary px-4 py-2 text-sm font-medium text-primary-foreground transition hover:bg-primary/90 cursor-pointer",
                        onclick: move |_| {
                            navigator().push(crate::route_paths::settings_ai());
                        },
                        "Open AI Settings"
                    }
                }
            }
        }
    }
}

#[cfg(feature = "direct_digital_payments")]
#[component]
pub(super) fn RoutstrSetupGate(
    base_url: Option<String>,
    on_key_received: EventHandler<String>,
) -> Element {
    use crate::components::routstr_settings_panel::{
        clear_pending_routstr_invoice, load_pending_routstr_invoice, save_pending_routstr_invoice,
    };

    let mut amount_input = use_signal(|| "1000".to_string());
    let mut invoice = use_signal(|| {
        let account_key = ai_chat_store::current_account_key();
        load_pending_routstr_invoice("create", &account_key)
    });
    let mut poll_paused = use_signal(|| false);
    let mut checking = use_signal(|| false);
    let mut creating = use_signal(|| false);
    let mut gate_error = use_signal(|| None::<String>);

    {
        let on_key = on_key_received;
        let poll_base = base_url.clone();
        use_future(move || {
            let on_key = on_key;
            let poll_base = poll_base.clone();
            async move {
                let mut attempts = 0u32;
                let mut last_invoice_id: Option<String> = None;
                loop {
                    let current = invoice.read().clone();
                    let paused = *poll_paused.read();
                    let Some(inv) = current else {
                        attempts = 0;
                        last_invoice_id = None;
                        platform::timer::sleep_ms(5000).await;
                        continue;
                    };
                    if paused {
                        platform::timer::sleep_ms(2000).await;
                        continue;
                    }
                    let is_fresh = last_invoice_id.as_deref() != Some(inv.invoice_id.as_str());
                    if is_fresh {
                        last_invoice_id = Some(inv.invoice_id.clone());
                        attempts = 0;
                    } else {
                        platform::timer::sleep_ms(5000).await;
                    }
                    if invoice.peek().as_ref().map(|cur| cur.invoice_id.as_str())
                        != Some(inv.invoice_id.as_str())
                        || *poll_paused.peek()
                    {
                        continue;
                    }
                    attempts += 1;
                    if attempts > 60 {
                        gate_error.set(Some(
                            "Automatic payment polling paused. Click \"Check Status\" if you already paid."
                                .to_string(),
                        ));
                        poll_paused.set(true);
                        attempts = 0;
                        continue;
                    }
                    let account_key = ai_chat_store::current_account_key();
                    if let Ok(status) = routstr::get_lightning_invoice_status_with_base(
                        poll_base.as_deref(),
                        &inv.invoice_id,
                    )
                    .await
                    {
                        if status.status.as_deref() == Some("paid") {
                            if let Some(api_key) = status.api_key {
                                clear_pending_routstr_invoice("create", &account_key).await;
                                invoice.set(None);
                                poll_paused.set(false);
                                gate_error.set(None);
                                on_key.call(api_key);
                                attempts = 0;
                                last_invoice_id = None;
                            } else {
                                gate_error.set(Some(
                                    "Payment confirmed, awaiting API key — click Check Status to retry."
                                        .to_string(),
                                ));
                            }
                        } else if status.status.as_deref() == Some("expired") {
                            clear_pending_routstr_invoice("create", &account_key).await;
                            gate_error.set(Some("Invoice expired.".to_string()));
                            invoice.set(None);
                            poll_paused.set(false);
                            attempts = 0;
                            last_invoice_id = None;
                        }
                    }
                }
            }
        });
    }

    let invoice_display = invoice.read().clone();
    let create_base = base_url.clone();
    let check_base = base_url;

    rsx! {
        div { class: "flex-1 flex items-center justify-center p-6",
            div { class: "max-w-md w-full rounded-2xl border border-border bg-card p-8 text-center shadow-sm",
                div { class: "mx-auto mb-4 flex h-14 w-14 items-center justify-center rounded-2xl bg-primary/10 text-primary",
                    SparklesIcon { class: "w-7 h-7".to_string() }
                }
                h2 { class: "text-2xl font-semibold", "Set Up Routstr" }
                p { class: "mt-2 text-sm text-muted-foreground",
                    "Decentralized AI inference paid with Bitcoin via Lightning or Cashu. Fund a session below or configure a node in AI settings."
                }
                if invoice_display.is_none() {
                    div { class: "mt-5 space-y-3",
                        div { class: "flex justify-center gap-2",
                            input {
                                r#type: "number",
                                class: "w-32 rounded-lg border border-border bg-background px-3 py-2 text-sm text-foreground focus:outline-none focus:ring-2 focus:ring-primary",
                                placeholder: "sats",
                                value: "{amount_input}",
                                oninput: move |e| amount_input.set(e.value()),
                            }
                            button {
                                r#type: "button",
                                class: "rounded-lg bg-primary px-4 py-2 text-sm font-medium text-primary-foreground transition hover:bg-primary/90 disabled:opacity-60 cursor-pointer",
                                disabled: *creating.read(),
                                onclick: move |_| {
                                    let amount = match amount_input.read().trim().parse::<u64>() {
                                        Ok(a) if a > 0 => a,
                                        _ => {
                                            gate_error.set(Some("Enter a valid amount in sats".to_string()));
                                            return;
                                        }
                                    };
                                    creating.set(true);
                                    gate_error.set(None);
                                    let account_key = ai_chat_store::current_account_key();
                                    let base = create_base.clone();
                                    spawn(async move {
                                        match routstr::create_lightning_invoice_with_base(
                                            base.as_deref(),
                                            amount,
                                            "create",
                                            None,
                                        )
                                        .await
                                        {
                                            Ok(inv) => {
                                                save_pending_routstr_invoice("create", &account_key, &inv).await;
                                                poll_paused.set(false);
                                                invoice.set(Some(inv));
                                            }
                                            Err(err) => gate_error.set(Some(err)),
                                        }
                                        creating.set(false);
                                    });
                                },
                                if *creating.read() { "Creating..." } else { "Create Session" }
                            }
                        }
                        p { class: "text-xs text-muted-foreground", "Minimum 1000 sats recommended" }
                    }
                }
                if let Some(err) = gate_error.read().as_ref() {
                    p { class: "mt-3 text-xs text-destructive", "{err}" }
                }
                if let Some(inv) = invoice_display.as_ref()
                    && let Some(bolt11) = inv.bolt11.as_deref()
                {
                    div { class: "mt-5 space-y-3 text-left",
                        LightningInvoicePanel {
                            invoice: bolt11.trim().to_uppercase(),
                            expected_sats: inv.amount_sats,
                        }
                        div { class: "flex flex-wrap justify-center gap-2",
                            button {
                                r#type: "button",
                                class: "rounded-lg border border-border px-3 py-1.5 text-xs transition hover:bg-accent disabled:opacity-60 cursor-pointer",
                                disabled: *checking.read(),
                                onclick: move |_| {
                                    let Some(inv) = invoice.read().clone() else {
                                        return;
                                    };
                                    let account_key = ai_chat_store::current_account_key();
                                    let base = check_base.clone();
                                    checking.set(true);
                                    gate_error.set(None);
                                    spawn(async move {
                                        match routstr::get_lightning_invoice_status_with_base(
                                            base.as_deref(),
                                            &inv.invoice_id,
                                        )
                                        .await
                                        {
                                            Ok(status) => {
                                                if status.status.as_deref() == Some("paid") {
                                                    if let Some(api_key) = status.api_key {
                                                        clear_pending_routstr_invoice("create", &account_key).await;
                                                        invoice.set(None);
                                                        poll_paused.set(false);
                                                        on_key_received.call(api_key);
                                                    } else {
                                                        gate_error.set(Some("Payment confirmed, awaiting API key — please retry.".to_string()));
                                                    }
                                                } else if status.status.as_deref() == Some("expired") {
                                                    clear_pending_routstr_invoice("create", &account_key).await;
                                                    invoice.set(None);
                                                    poll_paused.set(false);
                                                    gate_error.set(Some("Invoice expired.".to_string()));
                                                } else {
                                                    poll_paused.set(false);
                                                    gate_error.set(Some("Invoice is still pending payment.".to_string()));
                                                }
                                            }
                                            Err(err) => gate_error.set(Some(err)),
                                        }
                                        checking.set(false);
                                    });
                                },
                                if *checking.read() { "Checking..." } else { "Check Status" }
                            }
                            button {
                                r#type: "button",
                                class: "rounded-lg border border-border px-3 py-1.5 text-xs text-muted-foreground transition hover:bg-accent cursor-pointer",
                                onclick: move |_| {
                                    let account_key = ai_chat_store::current_account_key();
                                    invoice.set(None);
                                    poll_paused.set(false);
                                    gate_error.set(None);
                                    spawn(async move {
                                        clear_pending_routstr_invoice("create", &account_key).await;
                                    });
                                },
                                {tr("common.cancel")}
                            }
                        }
                    }
                }
                div { class: "mt-5",
                    button {
                        r#type: "button",
                        class: "rounded-lg border border-border px-4 py-2 text-sm transition hover:bg-accent cursor-pointer",
                        onclick: move |_| {
                            navigator().push(crate::route_paths::settings_ai());
                        },
                        "Open AI Settings"
                    }
                }
            }
        }
    }
}

#[component]
pub(super) fn ByokSetupGate() -> Element {
    rsx! {
        div { class: "flex-1 flex items-center justify-center p-6",
            div { class: "max-w-lg w-full rounded-2xl border border-border bg-card p-8 text-center shadow-sm space-y-5",
                div { class: "mx-auto flex h-14 w-14 items-center justify-center rounded-2xl bg-primary/10 text-primary",
                    SparklesIcon { class: "w-7 h-7".to_string() }
                }
                div { class: "space-y-2",
                    h2 { class: "text-2xl font-semibold text-foreground",
                        "Connect an AI Provider"
                    }
                    p { class: "text-sm text-muted-foreground",
                        "Bring your own API key or connect a local server in AI Settings to start chatting with Nostrich."
                    }
                }
                div { class: "grid grid-cols-2 gap-2 text-left",
                    for preset in ai_provider_store::CUSTOM_PROVIDER_PRESETS.iter() {
                        button {
                            key: "{preset.id}",
                            r#type: "button",
                            class: "rounded-xl border border-border bg-background/60 px-3 py-2.5 text-left transition hover:border-primary/40 hover:bg-accent/50 cursor-pointer",
                            onclick: move |_| {
                                navigator().push(crate::route_paths::settings_ai());
                            },
                            p { class: "text-xs font-semibold text-foreground", "{preset.name}" }
                            p { class: "text-[11px] text-muted-foreground truncate font-mono",
                                "{preset.default_model_hint}"
                            }
                        }
                    }
                }
                div { class: "pt-1",
                    button {
                        r#type: "button",
                        class: "inline-flex items-center gap-2 rounded-lg bg-primary px-4 py-2 text-sm font-medium text-primary-foreground transition hover:bg-primary/90 cursor-pointer",
                        onclick: move |_| {
                            navigator().push(crate::route_paths::settings_ai());
                        },
                        SettingsIcon { class: "w-4 h-4".to_string() }
                        "Open AI Settings"
                    }
                }
            }
        }
    }
}

#[component]
pub(super) fn ProviderSetupGate(provider_name: String) -> Element {
    rsx! {
        div { class: "flex-1 flex items-center justify-center p-6",
            div { class: "max-w-md w-full rounded-2xl border border-border bg-card p-8 text-center shadow-sm",
                div { class: "mx-auto mb-4 flex h-14 w-14 items-center justify-center rounded-2xl bg-primary/10 text-primary",
                    SparklesIcon { class: "w-7 h-7".to_string() }
                }
                h2 { class: "text-2xl font-semibold", "Configure {provider_name}" }
                p { class: "mt-2 text-sm text-muted-foreground",
                    "This provider needs configuration. Open AI settings to enter your API key."
                }
                div { class: "mt-5",
                    button {
                        r#type: "button",
                        class: "rounded-lg bg-primary px-4 py-2 text-sm font-medium text-primary-foreground transition hover:bg-primary/90 cursor-pointer",
                        onclick: move |_| {
                            navigator().push(crate::route_paths::settings_ai());
                        },
                        "Open AI Settings"
                    }
                }
            }
        }
    }
}

#[component]
pub(super) fn EmptyState(provider_name: String, model_name: String) -> Element {
    rsx! {
        div { class: "flex-1 flex items-center justify-center py-8",
            div { class: "max-w-xl text-center space-y-3",
                div { class: "mx-auto flex h-14 w-14 items-center justify-center rounded-2xl bg-primary/10 text-primary",
                    SparklesIcon { class: "w-7 h-7".to_string() }
                }
                h2 { class: "text-2xl font-bold tracking-tight text-foreground", "Ask Nostrich" }
                p { class: "text-sm text-muted-foreground",
                    "Connected to {provider_name} ({model_name}) with live streaming and Nostr Web-of-Trust tools."
                }
            }
        }
    }
}

pub(super) fn is_safe_inline_image_src(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("data:image/png;")
        || lower.starts_with("data:image/jpeg;")
        || lower.starts_with("data:image/webp;")
        || lower.starts_with("data:image/gif;")
        || lower.starts_with("blob:")
}

#[component]
pub(super) fn McpApprovalModal(approval: PendingMcpApproval, on_done: EventHandler<()>) -> Element {
    let open = use_signal(|| true);
    let mut approval_sig = use_signal(|| approval.clone());
    if *approval_sig.peek() != approval {
        approval_sig.set(approval.clone());
    }
    let on_close_approval = use_callback(move |()| {
        approval_sig.peek().resolve(false);
        on_done.call(());
    });
    let deny_on_click = approval.clone();
    let approve_on_click = approval.clone();
    rsx! {
        Modal {
            open,
            on_close: Some(on_close_approval),
            class: "relative w-full max-w-lg p-6 space-y-4".to_string(),
            DialogTitle { class: "text-lg font-semibold",
                "Approve External MCP Tool Call"
            }
            DialogDescription { class: "text-sm text-muted-foreground",
                "The assistant requested to invoke custom MCP tool(s). Review the server, endpoint, and arguments carefully before allowing execution."
            }
            div { class: "max-h-72 overflow-y-auto scrollbar-styled space-y-3",
                for call in approval.calls.iter() {
                    div {
                        key: "{call.call_id}",
                        class: "rounded-lg border border-border bg-muted/40 p-3 space-y-1.5 text-xs",
                        div { class: "flex items-center justify-between gap-2",
                            span { class: "font-semibold text-foreground", "{call.server_name}" }
                            code { class: "rounded bg-muted px-1.5 py-0.5 font-mono text-foreground", "{call.tool_name}" }
                        }
                        p { class: "font-mono text-muted-foreground break-all", "{call.endpoint}" }
                        pre { class: "max-h-36 overflow-auto rounded bg-background p-2 font-mono text-[11px] text-foreground whitespace-pre-wrap break-words border border-border",
                            "{call.arguments_pretty}"
                        }
                    }
                }
            }
            div { class: "flex justify-end gap-2 pt-2",
                button {
                    r#type: "button",
                    class: "rounded-lg border border-border px-4 py-2 text-sm font-medium hover:bg-accent transition cursor-pointer",
                    onclick: move |_| {
                        deny_on_click.resolve(false);
                        on_done.call(());
                    },
                    "Deny"
                }
                button {
                    r#type: "button",
                    class: "rounded-lg bg-primary px-4 py-2 text-sm font-medium text-primary-foreground hover:bg-primary/90 transition cursor-pointer",
                    onclick: move |_| {
                        approve_on_click.resolve(true);
                        on_done.call(());
                    },
                    "Approve & Run"
                }
            }
        }
    }
}

#[component]
pub(super) fn MessageBubble(
    message: DisplayMessage,
    can_regenerate: bool,
    is_editing: bool,
    mut editing_text: Signal<String>,
    provider_name: String,
    model_id: String,
    on_start_edit: EventHandler<MouseEvent>,
    on_cancel_edit: EventHandler<MouseEvent>,
    on_submit_edit: EventHandler<MouseEvent>,
    on_regenerate: EventHandler<MouseEvent>,
    on_remove_message: EventHandler<String>,
) -> Element {
    let is_user = message.role == DisplayRole::User;
    let mut reported = use_signal(|| false);
    let mut report_category_label = use_signal(|| None::<String>);
    let mut show_report_modal = use_signal(|| false);
    let mut copied = use_signal(|| false);
    let mut show_thinking = use_signal(|| false);
    let mut expanded_tools = use_signal(|| false);
    let copy_source = message.content.clone();
    let msg_id_for_modal = message.id.clone();
    let msg_id_for_remove = message.id.clone();
    let preview_for_modal = message.content.clone();
    let md_root_id = format!("ai-msg-md-{}", message.id);

    rsx! {
        div { class: if is_user { "flex min-w-0 justify-end" } else { "flex min-w-0 justify-start" },
            div {
                class: if is_user {
                    "max-w-[85%] sm:max-w-2xl min-w-0 overflow-hidden rounded-2xl bg-primary px-4 py-3 text-sm text-primary-foreground shadow-xs space-y-2"
                } else {
                    "max-w-4xl w-full min-w-0 overflow-hidden rounded-2xl border border-border bg-card px-4 py-3 text-sm text-foreground shadow-xs space-y-2.5"
                },
                if !is_user && *reported.read() {
                    div { class: "flex items-center justify-between gap-3 text-xs text-muted-foreground",
                        span {
                            if let Some(reason) = report_category_label.read().as_ref() {
                                "Response reported ({reason}) and hidden. You can switch models or providers in AI Settings."
                            } else {
                                "Response reported and hidden. You can switch models or providers in AI Settings."
                            }
                        }
                        button {
                            r#type: "button",
                            class: "shrink-0 text-primary hover:underline cursor-pointer",
                            onclick: move |_| reported.set(false),
                            "Undo"
                        }
                    }
                } else {
                    if is_user && is_editing {
                        div { class: "space-y-2",
                            textarea {
                                class: "w-full min-h-[72px] rounded-xl bg-background/15 p-2 text-sm text-primary-foreground placeholder:text-primary-foreground/70 focus:outline-hidden resize-y",
                                value: "{editing_text}",
                                oninput: move |evt| editing_text.set(evt.value()),
                            }
                            div { class: "flex justify-end gap-2",
                                button {
                                    r#type: "button",
                                    class: "rounded-lg bg-background/15 px-2.5 py-1 text-xs font-medium hover:bg-background/25 cursor-pointer",
                                    onclick: move |evt| on_cancel_edit.call(evt),
                                    {tr("common.cancel")}
                                }
                                button {
                                    r#type: "button",
                                    class: "rounded-lg bg-background px-2.5 py-1 text-xs font-semibold text-foreground hover:bg-background/90 cursor-pointer",
                                    onclick: move |evt| on_submit_edit.call(evt),
                                    "Save & Resend"
                                }
                            }
                        }
                    } else if is_user {
                        p { class: "whitespace-pre-wrap break-words", "{message.content}" }
                    } else {
                        // Collapsible Thinking block
                        if let Some(ref reasoning) = message.reasoning
                            && !reasoning.trim().is_empty()
                        {
                            div { class: "rounded-xl border border-border/60 bg-muted/40 overflow-hidden",
                                button {
                                    r#type: "button",
                                    class: "w-full flex items-center justify-between px-3 py-1.5 text-xs font-medium text-muted-foreground hover:text-foreground transition cursor-pointer",
                                    onclick: move |_| {
                                        let next = !*show_thinking.peek();
                                        show_thinking.set(next);
                                    },
                                    span { "Thinking process" }
                                    if *show_thinking.read() {
                                        ChevronUpIcon { class: "w-3.5 h-3.5".to_string() }
                                    } else {
                                        ChevronDownIcon { class: "w-3.5 h-3.5".to_string() }
                                    }
                                }
                                if *show_thinking.read() {
                                    div { class: "px-3 pb-2.5 pt-2 border-t border-border/50 text-xs text-muted-foreground whitespace-pre-wrap break-words",
                                        "{reasoning}"
                                    }
                                }
                            }
                        }

                        // Collapsible Tool-Call Trace Pills
                        if !message.tool_calls.is_empty() {
                            div { class: "rounded-xl border border-border/60 bg-muted/35 overflow-hidden",
                                button {
                                    r#type: "button",
                                    class: "w-full flex items-center justify-between gap-2 px-3 py-2 text-xs text-muted-foreground hover:text-foreground transition cursor-pointer",
                                    onclick: move |_| {
                                        let next = !*expanded_tools.peek();
                                        expanded_tools.set(next);
                                    },
                                    div { class: "flex items-center gap-1.5 min-w-0 truncate",
                                        SparklesIcon { class: "w-3.5 h-3.5 text-primary shrink-0".to_string() }
                                        span { class: "font-medium truncate",
                                            if message.tool_calls.len() == 1 {
                                                "{humanize_tool_name(&message.tool_calls[0].name)}"
                                            } else {
                                                "Ran {message.tool_calls.len()} tool calls"
                                            }
                                        }
                                    }
                                    if *expanded_tools.read() {
                                        ChevronUpIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                    } else {
                                        ChevronDownIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                    }
                                }
                                if *expanded_tools.read() {
                                    div { class: "px-3 pb-3 pt-2 border-t border-border/50 space-y-2",
                                        for call in message.tool_calls.iter() {
                                            div {
                                                key: "{call.id}",
                                                class: "rounded-lg border border-border/50 bg-background p-2.5 text-xs space-y-1",
                                                p { class: "font-mono font-semibold text-foreground", "{call.name}" }
                                                if !call.arguments.is_empty() && call.arguments != "{}" {
                                                    pre { class: "overflow-x-auto max-h-28 text-[11px] font-mono text-muted-foreground whitespace-pre-wrap break-words",
                                                        "{call.arguments}"
                                                    }
                                                }
                                                pre { class: "overflow-x-auto max-h-40 text-[11px] font-mono text-muted-foreground whitespace-pre-wrap break-words border-t border-border/40 pt-1",
                                                    "{call.result}"
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        if !message.content.is_empty() {
                            AiMarkdownContent {
                                content: message.content.clone(),
                                root_id: md_root_id,
                            }
                        }
                    }

                    if !message.images.is_empty() {
                        div { class: if message.content.is_empty() { "space-y-3" } else { "mt-2 space-y-3" },
                            for (index, image) in message.images.iter().enumerate() {
                                if let Some(href) = crate::utils::validation::safe_external_href(&image.url)
                                    .filter(|u| nostrblue_protocol::validation::is_public_media_url(u))
                                {
                                    if crate::platform::http::is_full_proxy_active() {
                                        a {
                                            key: "{message.id}-image-{index}",
                                            href: "{href}",
                                            target: "_blank",
                                            rel: "noreferrer noopener",
                                            class: "block rounded-xl border border-border bg-muted/50 px-3 py-2 text-xs text-primary hover:underline break-all",
                                            "External image paused in full proxy mode — open externally ↗"
                                        }
                                    } else {
                                        a {
                                            key: "{message.id}-image-{index}",
                                            href: "{href}",
                                            target: "_blank",
                                            rel: "noreferrer noopener",
                                            class: "block overflow-hidden rounded-xl border border-border bg-background transition hover:opacity-95",
                                            img {
                                                src: "{href}",
                                                alt: "{image.alt}",
                                                title: "{image.title}",
                                                referrerpolicy: "no-referrer",
                                                class: "max-h-96 w-full object-contain bg-background",
                                            }
                                        }
                                    }
                                } else if is_safe_inline_image_src(&image.url) {
                                    img {
                                        key: "{message.id}-image-{index}",
                                        src: "{image.url}",
                                        alt: "{image.alt}",
                                        title: "{image.title}",
                                        referrerpolicy: "no-referrer",
                                        class: "max-h-96 w-full object-contain bg-background rounded-xl border border-border",
                                    }
                                }
                            }
                        }
                    }

                    // Action footer (Copy + Edit on user; Copy + Regenerate + usage + mandatory Report on assistant)
                    if is_user && !is_editing {
                        div { class: "flex items-center justify-end gap-2 pt-1 text-[11px] text-primary-foreground/80",
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1 hover:text-primary-foreground cursor-pointer",
                                onclick: move |evt| on_start_edit.call(evt),
                                EditIcon { class: "w-3 h-3".to_string() }
                                "Edit"
                            }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1 hover:text-primary-foreground cursor-pointer",
                                onclick: move |_| {
                                    let val = copy_source.clone();
                                    spawn(async move {
                                        if platform::clipboard::copy_to_clipboard(&val).await.is_ok() {
                                            copied.set(true);
                                            platform::timer::sleep_ms(1600).await;
                                            copied.set(false);
                                        }
                                    });
                                },
                                if *copied.read() {
                                    CheckIcon { class: "w-3 h-3".to_string() }
                                    "Copied"
                                } else {
                                    CopyIcon { class: "w-3 h-3".to_string() }
                                    {tr("common.copy")}
                                }
                            }
                        }
                    } else if !is_user {
                        div { class: "flex flex-wrap items-center justify-between gap-2 pt-1.5 border-t border-border/50 text-[11px] text-muted-foreground",
                            div { class: "flex flex-wrap items-center gap-3",
                                if !message.content.is_empty() {
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1 hover:text-foreground transition cursor-pointer",
                                        onclick: move |_| {
                                            let val = copy_source.clone();
                                            spawn(async move {
                                                if platform::clipboard::copy_to_clipboard(&val).await.is_ok() {
                                                    copied.set(true);
                                                    platform::timer::sleep_ms(1600).await;
                                                    copied.set(false);
                                                }
                                            });
                                        },
                                        if *copied.read() {
                                            CheckIcon { class: "w-3.5 h-3.5 text-emerald-500".to_string() }
                                            "Copied"
                                        } else {
                                            CopyIcon { class: "w-3.5 h-3.5".to_string() }
                                            {tr("common.copy")}
                                        }
                                    }
                                }
                                if can_regenerate {
                                    button {
                                        r#type: "button",
                                        class: "inline-flex items-center gap-1 hover:text-foreground transition cursor-pointer",
                                        onclick: move |evt| on_regenerate.call(evt),
                                        RefreshIcon { class: "w-3.5 h-3.5".to_string() }
                                        "Regenerate"
                                    }
                                }
                                if let Some(ref usage) = message.usage {
                                    {
                                        let mut details = vec![format!(
                                            "Prompt: {} · Completion: {} · Total: {}",
                                            usage.prompt_tokens,
                                            usage.completion_tokens,
                                            usage.total_tokens
                                        )];
                                        if let Some(cached) = usage.cached_tokens {
                                            details.push(format!("Cached: {cached}"));
                                        }
                                        if let Some(created) = usage.cache_creation_tokens {
                                            details.push(format!("Cache write: {created}"));
                                        }
                                        if let Some(ref req_id) = message.routstr_request_id {
                                            details.push(format!("Request ID: {req_id}"));
                                        }
                                        let title_str = details.join(" · ");
                                        rsx! {
                                            span {
                                                title: "{title_str}",
                                                class: "inline-flex items-center rounded-full border border-border/60 bg-muted/40 px-2 py-0.5 text-[10px] font-mono text-muted-foreground",
                                                "{usage.prompt_tokens} in · {usage.completion_tokens} out"
                                            }
                                        }
                                    }
                                } else if let Some(ref req_id) = message.routstr_request_id {
                                    span {
                                        title: "Routstr Request ID: {req_id}",
                                        class: "text-[10px] font-mono text-muted-foreground/75 truncate max-w-[140px]",
                                        "req:{req_id}"
                                    }
                                }
                            }
                            // Mandatory AI Report action (Play Store Generative AI compliance)
                            button {
                                r#type: "button",
                                aria_label: "{tr(\"ai.report_response\")}",
                                class: "inline-flex items-center gap-1 text-muted-foreground/75 hover:text-foreground transition cursor-pointer",
                                onclick: move |_| {
                                    show_report_modal.set(true);
                                },
                                FlagIcon { class: "w-3 h-3".to_string() }
                                "Report"
                            }
                        }
                    }
                }
            }
            if !is_user && *show_report_modal.read() {
                AiReportModal {
                    open: show_report_modal,
                    message_id: msg_id_for_modal,
                    message_preview: preview_for_modal,
                    provider_name,
                    model_id,
                    surface: "ai-chat".to_string(),
                    on_submitted: move |sub: AiReportSubmission| {
                        if sub.remove_message {
                            on_remove_message.call(msg_id_for_remove.clone());
                        } else {
                            report_category_label.set(Some(sub.category.label().to_string()));
                            reported.set(true);
                        }
                    },
                }
            }
        }
    }
}
