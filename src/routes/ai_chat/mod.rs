mod logic;
#[cfg(test)]
mod tests;
mod types;

use crate::components::icons::{
    CameraIcon, CheckIcon, ChevronDownIcon, ChevronUpIcon, CopyIcon, CpuIcon, EditIcon, FlagIcon,
    GlobeIcon, ImageAltIcon, LockIcon, PanelsIcon, PlusIcon, RefreshIcon, SearchIcon, SendIcon,
    SettingsIcon, ShieldIcon, SparklesIcon, StarFilledIcon, StarIcon, TrashIcon, XIcon, ZapIcon,
};
use crate::components::markdown_enhancements::enhance_markdown_dom;
use crate::components::modal::{DialogDescription, DialogTitle, Modal};
use crate::components::{
    ClientInitializing, ImageUploadDialog, PpqImportForm, Sheet, SheetContent, SheetDescription,
    SheetFooter, SheetHeader, SheetSide, SheetTitle,
};
#[cfg(feature = "direct_digital_payments")]
use crate::components::LightningInvoicePanel;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::platform;
use crate::routes::sidebar::MobileMenuAvatarTrigger;
use crate::routes::Route;
use crate::services::ai_chat::{
    get_available_models, ChatModel, ChatModelKind, StreamCancelHandle,
};
use crate::services::ppq;
use crate::services::routstr;
use crate::stores::ai_chat_seed_store;
use crate::stores::ai_chat_store::{
    self, PersistedAiContext, PersistedChatMessage, PersistedChatState, PersistedConversation,
};
use crate::stores::ai_provider_store::{
    self, ppq_provider, resolve_providers, routstr_provider, AiProviderKind, AiProviderState,
    PpqAccountState, PROVIDER_STATE_SAVE_EVENT,
};
use crate::stores::nostr_client;
use crate::utils::markdown::render_markdown_no_images;
use dioxus::document;
use dioxus::prelude::*;

use logic::*;
use types::*;

pub const DEFAULT_CONVERSATION_TITLE: &str = "New Chat";
const AI_CHAT_HISTORY_LOAD_ENABLED: bool = true;
const AI_CHAT_HISTORY_SAVE_ENABLED: bool = true;
const AI_CHAT_HISTORY_SAVE_FAILURE_COOLDOWN_MS: u64 = 5_000;

/// Shared sanitized Markdown renderer with automatic code-block copy buttons
/// (used by both `/ai-chat` and `QuickAiDrawer`).
#[component]
pub fn AiMarkdownContent(content: String, root_id: String) -> Element {
    let rendered = render_markdown_no_images(&content);
    let id_for_effect = root_id.clone();
    let len_key = content.len();
    use_effect(use_reactive((&id_for_effect, &len_key), move |(rid, _)| {
        enhance_markdown_dom(&rid);
    }));
    rsx! {
        div {
            id: "{root_id}",
            class: "prose prose-sm max-w-none prose-neutral dark:prose-invert [&_p]:my-2 [&_pre]:overflow-x-auto [&_pre]:rounded-xl [&_pre]:bg-muted [&_pre]:p-3.5 [&_pre]:pt-9 [&_code]:rounded [&_code]:bg-muted [&_code]:px-1.5 [&_code]:py-0.5 [&_pre_code]:bg-transparent [&_pre_code]:p-0",
            dangerous_inner_html: "{rendered}",
        }
    }
}

#[component]
pub fn AIChat() -> Element {
    let mut messages = use_signal(Vec::<DisplayMessage>::new);
    let mut conversations = use_signal(Vec::<PersistedConversation>::new);
    let mut active_conversation_id = use_signal(|| None::<String>);
    let mut input = use_signal(String::new);
    let loading = use_signal(|| false);
    let streaming_text = use_signal(String::new);
    let streaming_reasoning = use_signal(String::new);
    let streaming_tool_status = use_signal(|| None::<String>);
    let mut cancel_handle = use_signal(|| None::<StreamCancelHandle>);
    let mut error = use_signal(|| None::<String>);
    let mut compose_notice = use_signal(|| None::<String>);
    let mut models = use_signal(Vec::<ChatModel>::new);
    let mut selected_model = use_signal(String::new);
    let mut pending_images = use_signal(Vec::<ChatImage>::new);
    let mut pending_mcp_approval = use_signal(|| None::<PendingMcpApproval>);
    let mut show_image_upload = use_signal(|| false);
    let mut show_conversation_sheet = use_signal(|| false);
    let mut show_desktop_rail = use_signal(|| true);
    let mut show_model_picker = use_signal(|| false);
    let mut show_provider_menu = use_signal(|| false);
    let thread_search = use_signal(String::new);
    let mut editing_conversation_id = use_signal(|| None::<String>);
    let mut editing_conversation_title = use_signal(String::new);
    let mut confirm_delete_conversation_id = use_signal(|| None::<String>);
    let mut editing_msg_id = use_signal(|| None::<String>);
    let mut editing_msg_text = use_signal(String::new);
    let mut provider_state = use_signal(AiProviderState::default);
    let mut providers = use_signal(|| vec![ppq_provider(None)]);
    let mut provider_state_loaded = use_signal(|| false);
    let mut provider_state_loading = use_signal(|| false);
    let mut ppq_bootstrap_loading = use_signal(|| false);
    let mut chat_history_loaded = use_signal(|| false);
    let mut chat_history_loading = use_signal(|| false);
    let chat_history_generation = use_stale_guard();
    let mut persisted_messages_dirty = use_signal(|| false);
    let persisted_messages_save_generation = use_stale_guard();
    let persisted_messages_save_in_flight = use_signal(|| false);
    let mut persisted_messages_failed_snapshot = use_signal(|| None::<FailedHistorySnapshot>);
    let failed_snapshot_retry_generation = use_stale_guard();
    let provider_models_generation = use_stale_guard();
    let balance_generation = use_stale_guard();
    let mut balance_label = use_signal(|| None::<String>);
    let mut balance_loading = use_signal(|| false);
    let mut initial_loaded_state = use_signal(PersistedChatState::default);
    let messages_container_id = use_signal(|| "ai-chat-messages".to_string());
    let mut last_account_key = use_signal(|| None::<String>);
    let mut pending_provider_save_snapshot = use_signal(|| None::<AiProviderState>);
    let mut pending_provider_save_min_event_id = use_signal(|| 0u64);
    let mut pending_provider_save_action = use_signal(PendingProviderSaveAction::default);

    let persisted_messages = use_memo(move || {
        messages
            .read()
            .iter()
            .cloned()
            .map(persisted_message_from_display)
            .collect::<Vec<PersistedChatMessage>>()
    });
    let persisted_chat_state = use_memo(move || PersistedChatState {
        conversations: conversations.read().clone(),
        active_conversation_id: active_conversation_id.read().clone(),
    });
    let active_conversation_id_value = active_conversation_id.read().clone();
    let persisted_messages_value = persisted_messages.read().clone();

    // Load provider state on mount
    use_effect(move || {
        if !AI_CHAT_PROVIDER_PERSISTENCE_ENABLED {
            provider_state_loaded.set(true);
            return;
        }
        if *provider_state_loaded.read() || *provider_state_loading.peek() {
            return;
        }
        provider_state_loading.set(true);
        spawn(async move {
            match ai_provider_store::load_provider_state().await {
                Ok(mut loaded_state) => {
                    let resolved = resolve_providers(&loaded_state);
                    if !resolved
                        .iter()
                        .any(|provider| provider.id == loaded_state.selected_provider_id)
                    {
                        loaded_state.selected_provider_id = ppq_provider(None).id;
                    }
                    providers.set(resolve_providers(&loaded_state));
                    provider_state.set(loaded_state);
                }
                Err(e) => {
                    error.set(Some(e));
                    let default_state = AiProviderState::default();
                    providers.set(resolve_providers(&default_state));
                    provider_state.set(default_state);
                }
            }
            provider_state_loading.set(false);
            provider_state_loaded.set(true);
        });
    });

    // Track async provider save acknowledgments
    use_effect(move || {
        let pending_snapshot = pending_provider_save_snapshot.read().clone();
        let Some(pending_snapshot) = pending_snapshot else {
            return;
        };
        let Some(event) = PROVIDER_STATE_SAVE_EVENT.read().clone() else {
            return;
        };
        if event.event_id <= *pending_provider_save_min_event_id.read()
            || event.snapshot != pending_snapshot
        {
            return;
        }

        let action = *pending_provider_save_action.read();
        pending_provider_save_snapshot.set(None);
        pending_provider_save_min_event_id.set(event.event_id);
        pending_provider_save_action.set(PendingProviderSaveAction::None);

        match event.result {
            Ok(()) => {
                if matches!(action, PendingProviderSaveAction::BootstrapPpq) {
                    ppq_bootstrap_loading.set(false);
                }
            }
            Err(err) => {
                error.set(Some(err));
                if matches!(action, PendingProviderSaveAction::BootstrapPpq) {
                    ppq_bootstrap_loading.set(false);
                }
            }
        }
    });

    // Auto-scroll message canvas on new messages or streaming growth
    use_effect(move || {
        let _ = messages.read().len();
        let _ = streaming_text.read().len() / 80;
        let id = messages_container_id.read().clone();
        spawn(async move {
            let script = format!(
                "(() => {{ const el = document.getElementById({}); if (el) {{ el.scrollTop = el.scrollHeight; return true; }} return false; }})()",
                crate::platform::editor_dom::js_string_literal(&id)
            );
            let _ = document::eval(&script).await;
        });
    });

    // Sync active conversation messages back into conversation list
    use_effect(use_reactive(
        (&active_conversation_id_value, &persisted_messages_value),
        move |(active_id, persisted_messages)| {
            if active_id.is_none() {
                return;
            }
            conversations.with_mut(|items| {
                sync_active_conversation_state(items, active_id.as_deref(), &persisted_messages);
            });
        },
    ));

    // Clear pending images if switching to a non-vision model
    use_effect(move || {
        let selected = selected_model.read().clone();
        let active_model = current_model(&models.read(), &selected);
        if active_model
            .as_ref()
            .is_some_and(|model| model.supports_image_input)
            || pending_images.read().is_empty()
        {
            return;
        }
        pending_images.set(Vec::new());
    });

    // Reset local state when active Nostr account changes
    use_effect(move || {
        let account_key = ai_chat_store::current_account_key();
        if last_account_key.read().as_deref() == Some(account_key.as_str()) {
            return;
        }
        last_account_key.set(Some(account_key));
        if let Some(h) = cancel_handle.write().take() {
            h.cancel();
        }
        let pending = pending_mcp_approval.write().take();
        if let Some(approval) = pending {
            approval.resolve(false);
        }
        messages.set(Vec::new());
        conversations.set(Vec::new());
        active_conversation_id.set(None);
        chat_history_loaded.set(false);
        chat_history_loading.set(false);
        persisted_messages_dirty.set(false);
        initial_loaded_state.set(PersistedChatState::default());
        show_conversation_sheet.set(false);
        editing_conversation_id.set(None);
        editing_conversation_title.set(String::new());
        confirm_delete_conversation_id.set(None);
        if !AI_CHAT_HISTORY_LOAD_ENABLED && !AI_CHAT_HISTORY_SAVE_ENABLED {
            return;
        }
        chat_history_generation.bump();
    });

    // Cooldown retry for failed history saves
    use_effect(move || {
        let failed_snapshot = persisted_messages_failed_snapshot.read().clone();
        let Some(failed_snapshot) = failed_snapshot else {
            return;
        };
        let account_key = ai_chat_store::current_account_key();
        let snapshot_key = history_save_snapshot_key(
            &account_key,
            &persisted_chat_state.read(),
            &initial_loaded_state.read(),
        );
        if failed_snapshot.snapshot_key != snapshot_key {
            persisted_messages_failed_snapshot.set(None);
            return;
        }
        let generation = failed_snapshot_retry_generation.bump();
        let elapsed =
            crate::platform::timestamp::now_millis().saturating_sub(failed_snapshot.failed_at_ms);
        let remaining_ms = AI_CHAT_HISTORY_SAVE_FAILURE_COOLDOWN_MS.saturating_sub(elapsed);
        spawn(async move {
            if remaining_ms > 0 {
                crate::platform::timer::sleep_ms(remaining_ms as u32).await;
            }
            if failed_snapshot_retry_generation.current() != generation {
                return;
            }
            if persisted_messages_failed_snapshot
                .read()
                .as_ref()
                .is_some_and(|current| {
                    current.snapshot_key == failed_snapshot.snapshot_key
                        && current.failed_at_ms == failed_snapshot.failed_at_ms
                })
            {
                persisted_messages_failed_snapshot.set(None);
            }
        });
    });

    // Load chat history for the active account
    use_effect(move || {
        if !AI_CHAT_HISTORY_LOAD_ENABLED {
            chat_history_loaded.set(true);
            return;
        }
        let provider_state_ready = *provider_state_loaded.read();
        let chat_history_ready = *chat_history_loaded.read();
        let generation = chat_history_generation.track();
        let account_key = ai_chat_store::current_account_key();

        if !provider_state_ready || chat_history_ready || *chat_history_loading.peek() {
            return;
        }

        chat_history_loading.set(true);
        spawn(async move {
            match ai_chat_store::load_chat_state(&account_key).await {
                Ok(state) => {
                    if !is_current_chat_history_request(
                        chat_history_generation,
                        &account_key,
                        generation,
                    ) {
                        return;
                    }
                    if *persisted_messages_dirty.read() || !messages.read().is_empty() {
                        if is_current_chat_history_request(
                            chat_history_generation,
                            &account_key,
                            generation,
                        ) {
                            initial_loaded_state.set(state);
                            chat_history_loaded.set(true);
                            chat_history_loading.set(false);
                        }
                        return;
                    }
                    let resolved_active_id = resolve_active_conversation_id(&state);
                    let active_messages = resolved_active_id
                        .as_deref()
                        .and_then(|id| {
                            state
                                .conversations
                                .iter()
                                .find(|conversation| conversation.id == id)
                        })
                        .map(|conversation| {
                            conversation
                                .messages
                                .iter()
                                .cloned()
                                .map(display_message_from_persisted)
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    initial_loaded_state.set(PersistedChatState {
                        conversations: state.conversations.clone(),
                        active_conversation_id: resolved_active_id.clone(),
                    });
                    persisted_messages_dirty.set(false);
                    conversations.set(state.conversations);
                    active_conversation_id.set(resolved_active_id);
                    messages.set(active_messages);
                }
                Err(e) => {
                    if !is_current_chat_history_request(
                        chat_history_generation,
                        &account_key,
                        generation,
                    ) {
                        return;
                    }
                    error.set(Some(e));
                }
            }
            if is_current_chat_history_request(chat_history_generation, &account_key, generation) {
                chat_history_loaded.set(true);
                chat_history_loading.set(false);
            }
        });
    });

    // Consume a promoted QuickAiDrawer session as a clean pinned Context Card
    // (zero unsent boilerplate user bubble!).
    use_effect(move || {
        if !*chat_history_loaded.read() {
            return;
        }
        let Some(promoted) = ai_chat_seed_store::take_promoted_ai_session() else {
            return;
        };
        let (context, initial_msgs, draft) =
            (promoted.context, promoted.messages, promoted.draft_input);

        let merged = merged_conversations_snapshot(
            &conversations.read(),
            active_conversation_id.read().as_deref(),
            &persisted_messages.read(),
        );
        let next_conv = conversation_with_context(context, initial_msgs);
        let next_messages: Vec<DisplayMessage> = next_conv
            .messages
            .iter()
            .cloned()
            .map(display_message_from_persisted)
            .collect();
        let next_active_id = next_conv.id.clone();
        let mut next_conversations = merged;
        next_conversations.push(next_conv);

        conversations.set(next_conversations);
        active_conversation_id.set(Some(next_active_id));
        let pending = pending_mcp_approval.write().take();
        if let Some(approval) = pending {
            approval.resolve(false);
        }
        messages.set(next_messages);
        input.set(draft);
        pending_images.set(Vec::new());
        compose_notice.set(None);
        error.set(None);
        show_conversation_sheet.set(false);
        editing_conversation_id.set(None);
        editing_conversation_title.set(String::new());
        confirm_delete_conversation_id.set(None);
        persisted_messages_dirty.set(true);
    });

    // Persist dirty chat history
    use_effect(move || {
        if !AI_CHAT_HISTORY_SAVE_ENABLED {
            return;
        }
        if *persisted_messages_save_in_flight.read() {
            return;
        }
        let account_key = ai_chat_store::current_account_key();
        let chat_history_ready = *chat_history_loaded.read();
        let persisted_messages_dirty_value = *persisted_messages_dirty.read();
        let initial_loaded_state_snapshot = initial_loaded_state.read().clone();
        let persisted_state_snapshot = persisted_chat_state.read().clone();
        let computed_snapshot_key = history_save_snapshot_key(
            &account_key,
            &persisted_state_snapshot,
            &initial_loaded_state_snapshot,
        );
        let failed_snapshot_cooldown_active = persisted_messages_failed_snapshot
            .read()
            .as_ref()
            .is_some_and(|failed| {
                failed.snapshot_key == computed_snapshot_key
                    && crate::platform::timestamp::now_millis().saturating_sub(failed.failed_at_ms)
                        <= AI_CHAT_HISTORY_SAVE_FAILURE_COOLDOWN_MS
            });

        if !chat_history_ready
            || !persisted_messages_dirty_value
            || persisted_state_snapshot == initial_loaded_state_snapshot
            || ai_chat_store::current_account_key() != account_key
            || failed_snapshot_cooldown_active
        {
            return;
        }

        let mut persisted_messages_dirty_signal = persisted_messages_dirty;
        let persisted_messages_save_generation_signal = persisted_messages_save_generation;
        let mut persisted_messages_save_in_flight_signal = persisted_messages_save_in_flight;
        let persisted_state_signal = persisted_chat_state;
        let chat_history_generation_signal = chat_history_generation;
        let mut initial_loaded_state_signal = initial_loaded_state;
        let mut persisted_messages_failed_snapshot_signal = persisted_messages_failed_snapshot;
        let generation = persisted_messages_save_generation_signal.bump();
        let chat_generation = chat_history_generation_signal.track();
        persisted_messages_save_in_flight_signal.set(true);
        spawn(async move {
            const MAX_SAVE_ATTEMPTS: u32 = 4;

            for attempt in 0..MAX_SAVE_ATTEMPTS {
                if persisted_messages_save_generation_signal.current() != generation
                    || chat_history_generation_signal.current() != chat_generation
                    || ai_chat_store::current_account_key() != account_key
                {
                    persisted_messages_save_in_flight_signal.set(false);
                    return;
                }

                let result = if persisted_state_snapshot.conversations.is_empty() {
                    ai_chat_store::clear_chat_state(&account_key).await
                } else {
                    ai_chat_store::save_chat_state(&account_key, &persisted_state_snapshot).await
                };

                match result {
                    Ok(()) => {
                        if persisted_messages_save_generation_signal.current() == generation
                            && chat_history_generation_signal.current() == chat_generation
                            && ai_chat_store::current_account_key() == account_key
                        {
                            let latest_persisted_state = persisted_state_signal.read().clone();
                            if latest_persisted_state == persisted_state_snapshot {
                                persisted_messages_dirty_signal.set(false);
                                initial_loaded_state_signal.set(persisted_state_snapshot.clone());
                            }
                            persisted_messages_failed_snapshot_signal.set(None);
                        }
                        persisted_messages_save_in_flight_signal.set(false);
                        return;
                    }
                    Err(e) => {
                        if attempt + 1 == MAX_SAVE_ATTEMPTS {
                            if persisted_messages_save_generation_signal.current() == generation
                                && chat_history_generation_signal.current() == chat_generation
                                && ai_chat_store::current_account_key() == account_key
                            {
                                error.set(Some(e));
                                persisted_messages_failed_snapshot_signal.set(Some(
                                    FailedHistorySnapshot {
                                        snapshot_key: computed_snapshot_key.clone(),
                                        failed_at_ms: crate::platform::timestamp::now_millis(),
                                    },
                                ));
                            }
                            persisted_messages_save_in_flight_signal.set(false);
                            return;
                        }
                        crate::platform::timer::sleep_ms((attempt + 1) * 100).await;
                    }
                }
            }
        });
    });

    // Discover available models whenever the selected provider changes
    use_effect(move || {
        let provider_state_ready = *provider_state_loaded.read();
        let selected_provider_id = provider_state.read().selected_provider_id.clone();

        if !provider_state_ready {
            return;
        }

        let available_providers = providers.read().clone();
        let local_generation = provider_models_generation.bump();
        spawn(async move {
            let Some(provider) = available_providers
                .into_iter()
                .find(|provider| provider.id == selected_provider_id)
            else {
                return;
            };

            if provider.requires_setup() {
                models.set(Vec::new());
                selected_model.set(String::new());
                error.set(None);
                return;
            }

            match get_available_models(&provider).await {
                Ok(available_models) => {
                    if provider_models_generation.current() != local_generation
                        || provider_state.read().selected_provider_id != provider.id
                    {
                        return;
                    }
                    let saved_model = provider_state
                        .read()
                        .selected_model_by_provider
                        .get(&provider.id)
                        .cloned();
                    let next_model = resolve_selected_model(
                        &selected_model.read(),
                        saved_model.as_deref(),
                        &available_models,
                    );

                    if provider_models_generation.current() != local_generation
                        || provider_state.read().selected_provider_id != provider.id
                    {
                        return;
                    }

                    models.set(available_models);

                    if !next_model.is_empty() {
                        selected_model.set(next_model.clone());
                        if saved_model.as_deref() != Some(next_model.as_str()) {
                            persist_selected_model(
                                provider.id.clone(),
                                next_model,
                                provider_state,
                                error,
                                pending_provider_save_snapshot,
                                pending_provider_save_min_event_id,
                                pending_provider_save_action,
                            );
                        }
                    } else {
                        selected_model.set(String::new());
                    }
                    error.set(None);
                }
                Err(e) => {
                    if provider_models_generation.current() != local_generation
                        || provider_state.read().selected_provider_id != provider.id
                    {
                        return;
                    }
                    models.set(Vec::new());
                    selected_model.set(String::new());
                    error.set(Some(e));
                }
            }
        });
    });

    // Live balance loader for PPQ & Routstr
    let mut refresh_balance = move |st: AiProviderState| {
        let stamp = balance_generation.bump();
        let prov_id = st.selected_provider_id.clone();
        if prov_id != ppq_provider(None).id && prov_id != routstr_provider(None).id {
            balance_label.set(None);
            balance_loading.set(false);
            return;
        }
        balance_loading.set(true);
        spawn(async move {
            let label = if prov_id == ppq_provider(None).id {
                if let Some(acct) = st.ppq_account.as_ref() {
                    let res = if !acct.credit_id.trim().is_empty() {
                        ppq::get_balance(&acct.credit_id).await
                    } else {
                        let key = acct
                            .managed_api_key
                            .as_deref()
                            .filter(|k| !k.trim().is_empty())
                            .unwrap_or(acct.api_key.as_str());
                        ppq::get_balance_with_api_key(key).await
                    };
                    res.ok().and_then(|b| {
                        b.amount.map(|amt| {
                            if b.currency.eq_ignore_ascii_case("USD") {
                                format!("${amt:.2}")
                            } else {
                                format!("{amt:.2} {}", b.currency)
                            }
                        })
                    })
                } else {
                    None
                }
            } else if prov_id == routstr_provider(None).id {
                if let Some(key) = st.routstr_api_key.as_deref().filter(|k| !k.trim().is_empty()) {
                    routstr::get_balance_with_base(st.routstr_base_url.as_deref(), key)
                        .await
                        .ok()
                        .and_then(|b| b.balance_msats.map(|m| format!("{} sats", m / 1000)))
                } else {
                    None
                }
            } else {
                None
            };
            if balance_generation.current() == stamp {
                balance_label.set(label);
                balance_loading.set(false);
            }
        });
    };

    use_effect(move || {
        if !*provider_state_loaded.read() {
            return;
        }
        let st = provider_state.read().clone();
        refresh_balance(st);
    });

    if !*nostr_client::CLIENT_INITIALIZED.read() || !*provider_state_loaded.read() {
        return rsx! { ClientInitializing {} };
    }

    let current_state_snapshot = provider_state.read().clone();
    let available_providers_snapshot = providers.read().clone();
    let active_provider = current_provider(&available_providers_snapshot, &current_state_snapshot);
    let needs_setup = active_provider.requires_setup();
    let active_model = current_model(&models.read(), selected_model.read().as_str());
    let supports_image_attachments = active_model
        .as_ref()
        .map(|model| model.supports_image_input)
        .unwrap_or(false);
    let has_pending_images = !pending_images.read().is_empty();
    let can_submit = match active_model.as_ref().map(|model| model.kind) {
        Some(ChatModelKind::Image) => !input.read().trim().is_empty(),
        Some(ChatModelKind::Chat) => {
            !input.read().trim().is_empty()
                || (has_pending_images
                    && active_model
                        .as_ref()
                        .is_some_and(|m| m.supports_image_input))
        }
        None => false,
    };
    let conversation_items = sorted_conversations(&conversations.read());
    let active_conversation = active_conversation_id
        .read()
        .as_deref()
        .and_then(|id| conversation_items.iter().find(|c| c.id == id))
        .cloned();
    let active_pinned_context = active_conversation
        .as_ref()
        .and_then(|c| c.context.clone());

    let mut start_new_chat = move || {
        if let Some(h) = cancel_handle.write().take() {
            h.cancel();
        }
        let merged = merged_conversations_snapshot(
            &conversations.read(),
            active_conversation_id.read().as_deref(),
            &persisted_messages.read(),
        );
        let conv = new_conversation();
        let mut next_conversations = merged;
        next_conversations.push(conv.clone());
        conversations.set(next_conversations);
        active_conversation_id.set(Some(conv.id));
        if let Some(approval) = pending_mcp_approval.write().take() {
            approval.resolve(false);
        }
        messages.set(Vec::new());
        input.set(String::new());
        pending_images.set(Vec::new());
        compose_notice.set(None);
        error.set(None);
        editing_conversation_id.set(None);
        editing_conversation_title.set(String::new());
        confirm_delete_conversation_id.set(None);
        persisted_messages_dirty.set(true);
        show_conversation_sheet.set(false);
    };

    let active_model_label = active_model
        .as_ref()
        .map(|m| m.name.clone())
        .unwrap_or_else(|| {
            if needs_setup {
                "Setup required".to_string()
            } else {
                "Select model".to_string()
            }
        });

    let provider_for_keydown = active_provider.clone();
    let provider_for_click = active_provider.clone();
    let provider_for_chips = active_provider.clone();
    let provider_for_regen = active_provider.clone();
    let provider_for_edit = active_provider.clone();
    let is_ppq_active = active_provider.provider_kind == AiProviderKind::Ppq;
    let ppq_opts = current_state_snapshot.ppq_options.clone();
    let pinned_for_provider = current_state_snapshot
        .pinned_models_by_provider
        .get(&active_provider.id)
        .cloned()
        .unwrap_or_default();

    rsx! {
        div { class: "flex-1 min-h-0 w-full flex flex-col bg-background overflow-hidden",
            // Mobile Conversations Sheet (< lg)
            Sheet {
                open: show_conversation_sheet(),
                on_open_change: move |open| {
                    show_conversation_sheet.set(open);
                    if !open {
                        editing_conversation_id.set(None);
                        editing_conversation_title.set(String::new());
                        confirm_delete_conversation_id.set(None);
                    }
                },
                SheetContent {
                    side: SheetSide::Left,
                    class: "w-[300px] max-w-[85vw] border-r border-border bg-background p-0 flex flex-col overflow-hidden".to_string(),
                    style: "gap: 0;",
                    SheetHeader { class: "px-4 pt-safe-top py-3 border-b border-border",
                        SheetTitle { "Conversations" }
                        SheetDescription {
                            if conversation_items.is_empty() {
                                "Start separate threads for different topics."
                            } else {
                                "{conversation_items.len()} saved thread(s)"
                            }
                        }
                    }
                    ConversationRailBody {
                        conversation_items: conversation_items.clone(),
                        active_conversation_id,
                        thread_search,
                        editing_conversation_id,
                        editing_conversation_title,
                        confirm_delete_conversation_id,
                        conversations,
                        persisted_messages,
                        pending_mcp_approval,
                        messages,
                        input,
                        pending_images,
                        compose_notice,
                        error,
                        persisted_messages_dirty,
                        show_conversation_sheet,
                        cancel_handle,
                    }
                    SheetFooter { class: "p-3 border-t border-border",
                        button {
                            r#type: "button",
                            class: "w-full inline-flex items-center justify-center gap-1.5 rounded-xl bg-primary px-4 py-2.5 text-sm font-medium text-primary-foreground transition hover:bg-primary/90 cursor-pointer",
                            onclick: move |_| start_new_chat(),
                            PlusIcon { class: "w-4 h-4".to_string() }
                            "New Chat"
                        }
                    }
                }
            }

            // Unified 52px Frosted Header (handles both mobile & desktop cleanly)
            header { class: "sticky top-0 z-20 border-b border-border bg-background/90 backdrop-blur-md pt-safe-top shrink-0",
                div { class: "h-[52px] flex items-center justify-between gap-2 px-3 lg:px-4",
                    // Left group: mobile menu / rail toggle + Provider Switcher
                    div { class: "flex items-center gap-1.5 min-w-0",
                        div { class: "lg:hidden shrink-0",
                            MobileMenuAvatarTrigger {}
                        }
                        button {
                            r#type: "button",
                            title: "Conversations",
                            aria_label: "Toggle conversations",
                            class: "inline-flex lg:hidden h-9 w-9 items-center justify-center rounded-xl text-muted-foreground hover:bg-accent hover:text-foreground transition cursor-pointer shrink-0",
                            onclick: move |_| show_conversation_sheet.set(true),
                            PanelsIcon { class: "w-4 h-4".to_string() }
                        }
                        button {
                            r#type: "button",
                            title: "Toggle history sidebar",
                            aria_label: "Toggle history sidebar",
                            class: "hidden lg:inline-flex h-9 w-9 items-center justify-center rounded-xl text-muted-foreground hover:bg-accent hover:text-foreground transition cursor-pointer shrink-0",
                            onclick: move |_| {
                                let next = !*show_desktop_rail.read();
                                show_desktop_rail.set(next);
                            },
                            PanelsIcon { class: "w-4 h-4".to_string() }
                        }

                        // Inline Provider Switcher pill
                        div { class: "relative shrink-0",
                            button {
                                r#type: "button",
                                disabled: *loading.read(),
                                class: "inline-flex items-center gap-1.5 h-8 rounded-full border border-border bg-card px-2.5 text-xs font-semibold text-foreground hover:bg-accent transition cursor-pointer disabled:opacity-50",
                                onclick: move |_| {
                                    let next = !*show_provider_menu.read();
                                    show_provider_menu.set(next);
                                },
                                SparklesIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                                span { class: "max-w-[92px] truncate", "{active_provider.name}" }
                                ChevronDownIcon { class: "w-3 h-3 text-muted-foreground".to_string() }
                            }
                            if *show_provider_menu.read() {
                                crate::components::PopoverBackdrop {
                                    on_close: move |_| show_provider_menu.set(false),
                                    z_class: "z-30".to_string(),
                                    stop_propagation: false,
                                    div {
                                        class: "fixed left-3 lg:left-[276px] top-[calc(var(--safe-area-top)+56px)] w-60 rounded-2xl border border-border bg-card shadow-xl p-1.5 space-y-0.5 z-40",
                                        onclick: move |e| e.stop_propagation(),
                                        for prov in available_providers_snapshot.iter() {
                                            {
                                                let pid = prov.id.clone();
                                                let is_cur = prov.id == active_provider.id;
                                                let needs = prov.requires_setup();
                                                rsx! {
                                                    button {
                                                        key: "{prov.id}",
                                                        r#type: "button",
                                                        class: if is_cur {
                                                            "w-full flex items-center justify-between gap-2 rounded-xl bg-primary/10 px-3 py-2 text-left text-xs font-semibold text-primary cursor-pointer"
                                                        } else {
                                                            "w-full flex items-center justify-between gap-2 rounded-xl px-3 py-2 text-left text-xs font-medium text-foreground hover:bg-accent transition cursor-pointer"
                                                        },
                                                        onclick: move |_| {
                                                            show_provider_menu.set(false);
                                                            let mut next = provider_state.read().clone();
                                                            next.selected_provider_id = pid.clone();
                                                            persist_provider_state(
                                                                next,
                                                                provider_state,
                                                                error,
                                                                pending_provider_save_snapshot,
                                                                pending_provider_save_min_event_id,
                                                                pending_provider_save_action,
                                                            );
                                                        },
                                                        span { class: "truncate", "{prov.name}" }
                                                        if needs {
                                                            span { class: "text-[10px] text-amber-600 dark:text-amber-400 shrink-0", "Setup" }
                                                        } else if is_cur {
                                                            CheckIcon { class: "w-3.5 h-3.5 shrink-0".to_string() }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        div { class: "my-1 border-t border-border" }
                                        button {
                                            r#type: "button",
                                            class: "w-full flex items-center gap-2 rounded-xl px-3 py-2 text-left text-xs text-muted-foreground hover:bg-accent hover:text-foreground transition cursor-pointer",
                                            onclick: move |_| {
                                                show_provider_menu.set(false);
                                                navigator().push(Route::SettingsAi {});
                                            },
                                            SettingsIcon { class: "w-3.5 h-3.5".to_string() }
                                            "AI Provider Settings..."
                                        }
                                    }
                                }
                            }
                        }

                        // Command Model Picker Pill
                        button {
                            r#type: "button",
                            disabled: models.read().is_empty() || *loading.read() || needs_setup,
                            class: "inline-flex items-center gap-1.5 h-8 min-w-0 max-w-[165px] sm:max-w-[260px] rounded-full border border-border bg-card px-3 text-xs font-medium text-foreground hover:bg-accent transition cursor-pointer disabled:opacity-50",
                            onclick: move |_| show_model_picker.set(true),
                            if active_model.as_ref().is_some_and(|m| m.kind == ChatModelKind::Image) {
                                ImageAltIcon { class: "w-3.5 h-3.5 text-primary shrink-0".to_string() }
                            } else {
                                CpuIcon { class: "w-3.5 h-3.5 text-muted-foreground shrink-0".to_string() }
                            }
                            span { class: "truncate", "{active_model_label}" }
                            ChevronDownIcon { class: "w-3 h-3 text-muted-foreground shrink-0".to_string() }
                        }
                    }

                    // Right group: Live Balance Pill + New Chat + Clear + Settings
                    div { class: "flex items-center gap-1.5 shrink-0",
                        if let Some(bal) = balance_label.read().as_ref() {
                            div { class: "hidden sm:inline-flex items-center gap-1 h-8 rounded-full border border-border bg-card pl-2.5 pr-1 text-xs font-medium text-foreground",
                                ZapIcon { class: "w-3.5 h-3.5 text-amber-500".to_string() }
                                span { "{bal}" }
                                button {
                                    r#type: "button",
                                    title: "Refresh balance",
                                    aria_label: "Refresh balance",
                                    disabled: *balance_loading.read(),
                                    class: "p-1 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                                    onclick: move |_| refresh_balance(provider_state.read().clone()),
                                    RefreshIcon { class: if *balance_loading.read() { "w-3 h-3 animate-spin".to_string() } else { "w-3 h-3".to_string() } }
                                }
                            }
                        }
                        button {
                            r#type: "button",
                            title: "New chat",
                            aria_label: "New chat",
                            disabled: *loading.read(),
                            class: "inline-flex h-8 w-8 items-center justify-center rounded-lg border border-border text-muted-foreground hover:bg-accent hover:text-foreground transition cursor-pointer disabled:opacity-50",
                            onclick: move |_| start_new_chat(),
                            PlusIcon { class: "w-4 h-4".to_string() }
                        }
                        if !messages.read().is_empty() {
                            button {
                                r#type: "button",
                                title: "Clear messages",
                                aria_label: "Clear messages",
                                disabled: *loading.read(),
                                class: "hidden sm:inline-flex h-8 w-8 items-center justify-center rounded-lg border border-border text-muted-foreground hover:bg-accent hover:text-foreground transition cursor-pointer disabled:opacity-50",
                                onclick: move |_| {
                                    messages.set(Vec::new());
                                    persisted_messages_dirty.set(true);
                                    error.set(None);
                                    compose_notice.set(None);
                                },
                                TrashIcon { class: "w-4 h-4".to_string() }
                            }
                        }
                        button {
                            r#type: "button",
                            title: "AI settings",
                            aria_label: "AI settings",
                            disabled: *loading.read(),
                            class: "inline-flex h-8 w-8 items-center justify-center rounded-lg border border-border text-muted-foreground hover:bg-accent hover:text-foreground transition cursor-pointer disabled:opacity-50",
                            onclick: move |_| {
                                navigator().push(Route::SettingsAi {});
                            },
                            SettingsIcon { class: "w-4 h-4".to_string() }
                        }
                    }
                }
            }

            // Two-pane body
            div { class: "flex-1 flex min-h-0 overflow-hidden",
                // Desktop collapsible thread sidebar (>= lg)
                if *show_desktop_rail.read() {
                    aside { class: "hidden lg:flex w-[280px] xl:w-[300px] shrink-0 border-r border-border bg-card/30 flex-col overflow-hidden",
                        div { class: "p-3 border-b border-border/60 shrink-0",
                            button {
                                r#type: "button",
                                disabled: *loading.read(),
                                class: "w-full inline-flex items-center justify-center gap-1.5 rounded-xl bg-primary px-3 py-2 text-xs font-semibold text-primary-foreground hover:bg-primary/90 transition cursor-pointer disabled:opacity-50",
                                onclick: move |_| start_new_chat(),
                                PlusIcon { class: "w-4 h-4".to_string() }
                                "New Chat"
                            }
                        }
                        ConversationRailBody {
                            conversation_items: conversation_items.clone(),
                            active_conversation_id,
                            thread_search,
                            editing_conversation_id,
                            editing_conversation_title,
                            confirm_delete_conversation_id,
                            conversations,
                            persisted_messages,
                            pending_mcp_approval,
                            messages,
                            input,
                            pending_images,
                            compose_notice,
                            error,
                            persisted_messages_dirty,
                            show_conversation_sheet,
                            cancel_handle,
                        }
                    }
                }

                // Main reading canvas + glass composer dock
                div { class: "flex-1 flex flex-col min-w-0 min-h-0 overflow-hidden",
                    div {
                        id: "{messages_container_id}",
                        class: "flex-1 overflow-y-auto scrollbar-minimal",
                        div { class: "mx-auto flex min-h-full w-full max-w-4xl flex-col gap-5 px-4 sm:px-6 lg:px-8 py-6",
                            if needs_setup {
                                if active_provider.id == ppq_provider(None).id {
                                    PpqSetupGate {
                                        loading: ppq_bootstrap_loading,
                                        on_create_account: move |_| {
                                            if *ppq_bootstrap_loading.read() {
                                                return;
                                            }
                                            ppq_bootstrap_loading.set(true);
                                            error.set(None);
                                            spawn(async move {
                                                match ppq::create_account().await {
                                                    Ok(account) => {
                                                        let mut next_state = provider_state.read().clone();
                                                        next_state.selected_provider_id = ppq_provider(None).id;
                                                        next_state.ppq_account = Some(PpqAccountState {
                                                            credit_id: account.credit_id,
                                                            api_key: account.api_key,
                                                            managed_api_key: None,
                                                            active_api_key_id: None,
                                                        });
                                                        if let Err(err) = ai_provider_store::cache_provider_state(&next_state) {
                                                            error.set(Some(err));
                                                            ppq_bootstrap_loading.set(false);
                                                            return;
                                                        }
                                                        providers.set(resolve_providers(&next_state));
                                                        provider_state.set(next_state.clone());
                                                        pending_provider_save_snapshot.set(Some(next_state.clone()));
                                                        pending_provider_save_min_event_id.set(
                                                            PROVIDER_STATE_SAVE_EVENT
                                                                .read()
                                                                .as_ref()
                                                                .map(|e| e.event_id)
                                                                .unwrap_or(0),
                                                        );
                                                        pending_provider_save_action.set(PendingProviderSaveAction::BootstrapPpq);
                                                        ai_provider_store::schedule_provider_state_save(next_state);
                                                    }
                                                    Err(err) => {
                                                        error.set(Some(err));
                                                        ppq_bootstrap_loading.set(false);
                                                    }
                                                }
                                            });
                                        },
                                        on_import_account: move |account: PpqAccountState| {
                                            let mut next_state = provider_state.read().clone();
                                            next_state.selected_provider_id = ppq_provider(None).id;
                                            next_state.ppq_account = Some(account);
                                            if let Err(err) = ai_provider_store::cache_provider_state(&next_state) {
                                                error.set(Some(err));
                                                return;
                                            }
                                            providers.set(resolve_providers(&next_state));
                                            provider_state.set(next_state.clone());
                                            pending_provider_save_snapshot.set(Some(next_state.clone()));
                                            pending_provider_save_min_event_id.set(
                                                PROVIDER_STATE_SAVE_EVENT
                                                    .read()
                                                    .as_ref()
                                                    .map(|e| e.event_id)
                                                    .unwrap_or(0),
                                            );
                                            ai_provider_store::schedule_provider_state_save(next_state);
                                        },
                                    }
                                } else if active_provider.id == routstr_provider(None).id {
                                    RoutstrSetupGate {
                                        base_url: current_state_snapshot.routstr_base_url.clone(),
                                        on_key_received: move |api_key: String| {
                                            let mut next_state = provider_state.read().clone();
                                            next_state.selected_provider_id = routstr_provider(None).id;
                                            next_state.routstr_api_key = Some(api_key);
                                            if let Err(err) = ai_provider_store::cache_provider_state(&next_state) {
                                                error.set(Some(err));
                                                return;
                                            }
                                            providers.set(resolve_providers(&next_state));
                                            provider_state.set(next_state.clone());
                                            pending_provider_save_snapshot.set(Some(next_state.clone()));
                                            pending_provider_save_min_event_id.set(
                                                PROVIDER_STATE_SAVE_EVENT
                                                    .read()
                                                    .as_ref()
                                                    .map(|e| e.event_id)
                                                    .unwrap_or(0),
                                            );
                                            ai_provider_store::schedule_provider_state_save(next_state);
                                        },
                                    }
                                } else {
                                    ProviderSetupGate { provider_name: active_provider.name.clone() }
                                }
                            } else {
                                // Pinned Context Card (if conversation was promoted or seeded)
                                if let Some(ctx) = active_pinned_context.as_ref() {
                                    PinnedContextCard {
                                        context: ctx.clone(),
                                        show_chips: messages.read().is_empty() && !*loading.read(),
                                        disabled: selected_model.read().is_empty() || *loading.read(),
                                        on_pick_prompt: move |prompt: String| {
                                            submit_message(
                                                input,
                                                Some(prompt),
                                                models,
                                                selected_model,
                                                pending_images,
                                                loading,
                                                streaming_text,
                                                streaming_reasoning,
                                                streaming_tool_status,
                                                cancel_handle,
                                                error,
                                                compose_notice,
                                                messages,
                                                conversations,
                                                active_conversation_id,
                                                persisted_messages_dirty,
                                                pending_mcp_approval,
                                                provider_for_chips.clone(),
                                                provider_state.read().clone(),
                                                false,
                                            );
                                        },
                                    }
                                }

                                if messages.read().is_empty() && active_pinned_context.is_none() {
                                    EmptyState {
                                        provider_name: active_provider.name.clone(),
                                        model_name: active_model_label.clone(),
                                    }
                                } else {
                                    {
                                        let msg_list = messages.read().clone();
                                        let last_idx = msg_list.len().saturating_sub(1);
                                        rsx! {
                                            for (idx, message) in msg_list.into_iter().enumerate() {
                                                {
                                                    let is_last_assistant =
                                                        idx == last_idx && message.role == DisplayRole::Assistant;
                                                    let is_editing_this =
                                                        editing_msg_id.read().as_deref() == Some(message.id.as_str());
                                                    let msg_id_for_edit = message.id.clone();
                                                    let msg_content_for_edit = message.content.clone();
                                                    let prov_regen = provider_for_regen.clone();
                                                    let prov_edit = provider_for_edit.clone();
                                                    rsx! {
                                                        MessageBubble {
                                                            key: "{message.id}",
                                                            message,
                                                            can_regenerate: is_last_assistant && !*loading.read(),
                                                            is_editing: is_editing_this,
                                                            editing_text: editing_msg_text,
                                                            on_start_edit: move |_| {
                                                                editing_msg_id.set(Some(msg_id_for_edit.clone()));
                                                                editing_msg_text.set(msg_content_for_edit.clone());
                                                            },
                                                            on_cancel_edit: move |_| {
                                                                editing_msg_id.set(None);
                                                                editing_msg_text.set(String::new());
                                                            },
                                                            on_submit_edit: move |_| {
                                                                let edited = editing_msg_text.read().trim().to_string();
                                                                if edited.is_empty() || *loading.read() {
                                                                    return;
                                                                }
                                                                let mut trimmed_msgs: Vec<DisplayMessage> =
                                                                    messages.read().iter().take(idx).cloned().collect();
                                                                if let Some(orig) = messages.read().get(idx) {
                                                                    let mut updated = orig.clone();
                                                                    updated.content = edited;
                                                                    trimmed_msgs.push(updated);
                                                                }
                                                                messages.set(trimmed_msgs);
                                                                persisted_messages_dirty.set(true);
                                                                editing_msg_id.set(None);
                                                                editing_msg_text.set(String::new());
                                                                submit_message(
                                                                    input,
                                                                    None,
                                                                    models,
                                                                    selected_model,
                                                                    pending_images,
                                                                    loading,
                                                                    streaming_text,
                                                                    streaming_reasoning,
                                                                    streaming_tool_status,
                                                                    cancel_handle,
                                                                    error,
                                                                    compose_notice,
                                                                    messages,
                                                                    conversations,
                                                                    active_conversation_id,
                                                                    persisted_messages_dirty,
                                                                    pending_mcp_approval,
                                                                    prov_edit.clone(),
                                                                    provider_state.read().clone(),
                                                                    true,
                                                                );
                                                            },
                                                            on_regenerate: move |_| {
                                                                if *loading.read() {
                                                                    return;
                                                                }
                                                                let mut next = messages.read().clone();
                                                                while next.last().is_some_and(|m| m.role == DisplayRole::Assistant) {
                                                                    next.pop();
                                                                }
                                                                if next.is_empty() {
                                                                    return;
                                                                }
                                                                messages.set(next);
                                                                persisted_messages_dirty.set(true);
                                                                submit_message(
                                                                    input,
                                                                    None,
                                                                    models,
                                                                    selected_model,
                                                                    pending_images,
                                                                    loading,
                                                                    streaming_text,
                                                                    streaming_reasoning,
                                                                    streaming_tool_status,
                                                                    cancel_handle,
                                                                    error,
                                                                    compose_notice,
                                                                    messages,
                                                                    conversations,
                                                                    active_conversation_id,
                                                                    persisted_messages_dirty,
                                                                    pending_mcp_approval,
                                                                    prov_regen.clone(),
                                                                    provider_state.read().clone(),
                                                                    true,
                                                                );
                                                            },
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }

                            // Isolated live streaming bubble
                            if *loading.read() {
                                StreamingBubble {
                                    streaming_text,
                                    streaming_reasoning,
                                    streaming_tool_status,
                                }
                            }

                            if let Some(err) = error.read().as_ref() {
                                div { class: "rounded-2xl border border-destructive/30 bg-destructive/10 px-4 py-3 text-sm text-destructive",
                                    "{err}"
                                }
                            }

                            if let Some(notice) = compose_notice.read().as_ref() {
                                div { class: "rounded-2xl border border-amber-500/25 bg-amber-500/10 px-4 py-3 text-sm text-amber-700 dark:text-amber-300",
                                    "{notice}"
                                }
                            }
                        }
                    }

                    // Glass Composer Dock
                    div { class: "border-t border-border bg-background/95 backdrop-blur-md shrink-0",
                        div { class: "mx-auto w-full max-w-4xl px-3 sm:px-6 lg:px-8 py-3 space-y-2",
                            // PPQ per-request privacy / search / auto-route toggles
                            if is_ppq_active && !needs_setup {
                                div { class: "flex flex-wrap items-center gap-1.5",
                                    PpqTogglePill {
                                        label: "Web Search",
                                        active: ppq_opts.web_search,
                                        disabled: *loading.read(),
                                        on_toggle: move |_| {
                                            let mut next = provider_state.read().clone();
                                            next.ppq_options.web_search = !next.ppq_options.web_search;
                                            persist_provider_state(
                                                next,
                                                provider_state,
                                                error,
                                                pending_provider_save_snapshot,
                                                pending_provider_save_min_event_id,
                                                pending_provider_save_action,
                                            );
                                        },
                                        GlobeIcon { class: "w-3 h-3".to_string() }
                                    }
                                    PpqTogglePill {
                                        label: "ZDR",
                                        active: ppq_opts.zdr,
                                        disabled: *loading.read(),
                                        on_toggle: move |_| {
                                            let mut next = provider_state.read().clone();
                                            next.ppq_options.zdr = !next.ppq_options.zdr;
                                            persist_provider_state(
                                                next,
                                                provider_state,
                                                error,
                                                pending_provider_save_snapshot,
                                                pending_provider_save_min_event_id,
                                                pending_provider_save_action,
                                            );
                                        },
                                        ShieldIcon { class: "w-3 h-3".to_string() }
                                    }
                                    PpqTogglePill {
                                        label: "PII Redact",
                                        active: ppq_opts.pii_redaction,
                                        disabled: *loading.read(),
                                        on_toggle: move |_| {
                                            let mut next = provider_state.read().clone();
                                            next.ppq_options.pii_redaction = !next.ppq_options.pii_redaction;
                                            persist_provider_state(
                                                next,
                                                provider_state,
                                                error,
                                                pending_provider_save_snapshot,
                                                pending_provider_save_min_event_id,
                                                pending_provider_save_action,
                                            );
                                        },
                                        LockIcon { class: "w-3 h-3".to_string() }
                                    }
                                    PpqTogglePill {
                                        label: "Auto-Route",
                                        active: ppq_opts.auto_route,
                                        disabled: *loading.read(),
                                        on_toggle: move |_| {
                                            let mut next = provider_state.read().clone();
                                            next.ppq_options.auto_route = !next.ppq_options.auto_route;
                                            persist_provider_state(
                                                next,
                                                provider_state,
                                                error,
                                                pending_provider_save_snapshot,
                                                pending_provider_save_min_event_id,
                                                pending_provider_save_action,
                                            );
                                        },
                                        SparklesIcon { class: "w-3 h-3".to_string() }
                                    }
                                }
                            }

                            div { class: "rounded-2xl border border-border bg-card p-3 shadow-sm",
                                if !pending_images.read().is_empty() {
                                    div { class: "mb-3 flex flex-wrap gap-2.5",
                                        for (index, image) in pending_images.read().iter().enumerate() {
                                            div {
                                                key: "pending-image-{index}",
                                                class: "relative overflow-hidden rounded-xl border border-border bg-background",
                                                img {
                                                    src: "{image.url}",
                                                    alt: "{image.alt}",
                                                    title: "{image.title}",
                                                    class: "h-20 w-20 object-cover",
                                                }
                                                button {
                                                    r#type: "button",
                                                    aria_label: "Remove image",
                                                    class: "absolute right-1 top-1 inline-flex h-6 w-6 items-center justify-center rounded-full bg-background/90 text-foreground shadow-sm transition hover:bg-background cursor-pointer",
                                                    onclick: move |_| {
                                                        compose_notice.set(None);
                                                        pending_images.with_mut(|images| {
                                                            if index < images.len() {
                                                                images.remove(index);
                                                            }
                                                        });
                                                    },
                                                    XIcon { class: "w-3.5 h-3.5".to_string() }
                                                }
                                            }
                                        }
                                    }
                                }
                                textarea {
                                    class: "min-h-[64px] max-h-40 w-full resize-none bg-transparent text-sm text-foreground placeholder:text-muted-foreground focus:outline-hidden disabled:cursor-not-allowed disabled:opacity-60",
                                    placeholder: if needs_setup {
                                        "Complete provider setup or switch providers above..."
                                    } else if active_model.as_ref().is_some_and(|model| model.kind == ChatModelKind::Image) {
                                        "Describe the image you want to generate..."
                                    } else if selected_model.read().is_empty() {
                                        "Select a model to start..."
                                    } else {
                                        "Message Nostrich..."
                                    },
                                    value: "{input}",
                                    disabled: selected_model.read().is_empty() || *loading.read() || needs_setup,
                                    oninput: move |evt| {
                                        compose_notice.set(None);
                                        input.set(evt.value());
                                    },
                                    onkeydown: move |evt| {
                                        if evt.key() == Key::Enter && !evt.modifiers().shift() {
                                            evt.prevent_default();
                                            submit_message(
                                                input,
                                                None,
                                                models,
                                                selected_model,
                                                pending_images,
                                                loading,
                                                streaming_text,
                                                streaming_reasoning,
                                                streaming_tool_status,
                                                cancel_handle,
                                                error,
                                                compose_notice,
                                                messages,
                                                conversations,
                                                active_conversation_id,
                                                persisted_messages_dirty,
                                                pending_mcp_approval,
                                                provider_for_keydown.clone(),
                                                provider_state.read().clone(),
                                                false,
                                            );
                                        }
                                    },
                                }
                                div { class: "mt-2 flex items-center justify-between gap-3",
                                    div { class: "flex items-center gap-2",
                                        if supports_image_attachments {
                                            button {
                                                r#type: "button",
                                                class: "inline-flex h-9 w-9 items-center justify-center rounded-xl border border-border text-muted-foreground transition hover:bg-accent hover:text-foreground cursor-pointer disabled:opacity-50",
                                                title: "Attach image",
                                                aria_label: "Attach image",
                                                disabled: selected_model.read().is_empty() || *loading.read() || needs_setup,
                                                onclick: move |_| show_image_upload.set(true),
                                                CameraIcon { class: "w-4 h-4".to_string() }
                                            }
                                        }
                                        p { class: "text-[11px] text-muted-foreground hidden sm:block",
                                            if active_model.as_ref().is_some_and(|model| model.kind == ChatModelKind::Image) {
                                                "Enter to generate · Shift+Enter for newline"
                                            } else {
                                                "Enter to send · Shift+Enter for newline"
                                            }
                                        }
                                    }
                                    if *loading.read() {
                                        button {
                                            r#type: "button",
                                            class: "inline-flex h-9 items-center gap-1.5 rounded-xl bg-destructive px-3.5 text-xs font-semibold text-destructive-foreground transition hover:bg-destructive/90 cursor-pointer",
                                            onclick: move |_| {
                                                if let Some(h) = cancel_handle.write().take() {
                                                    h.cancel();
                                                }
                                            },
                                            span { class: "w-2.5 h-2.5 rounded-xs bg-current" }
                                            "Stop"
                                        }
                                    } else {
                                        button {
                                            r#type: "button",
                                            aria_label: "Send message",
                                            class: if !can_submit || selected_model.read().is_empty() || needs_setup {
                                                "inline-flex h-9 w-9 items-center justify-center rounded-xl bg-muted text-muted-foreground cursor-not-allowed"
                                            } else {
                                                "inline-flex h-9 w-9 items-center justify-center rounded-xl bg-primary text-primary-foreground transition hover:bg-primary/90 cursor-pointer"
                                            },
                                            disabled: !can_submit || selected_model.read().is_empty() || needs_setup,
                                            onclick: move |_| {
                                                submit_message(
                                                    input,
                                                    None,
                                                    models,
                                                    selected_model,
                                                    pending_images,
                                                    loading,
                                                    streaming_text,
                                                    streaming_reasoning,
                                                    streaming_tool_status,
                                                    cancel_handle,
                                                    error,
                                                    compose_notice,
                                                    messages,
                                                    conversations,
                                                    active_conversation_id,
                                                    persisted_messages_dirty,
                                                    pending_mcp_approval,
                                                    provider_for_click.clone(),
                                                    provider_state.read().clone(),
                                                    false,
                                                );
                                            },
                                            SendIcon { class: "w-4 h-4".to_string() }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // Command Model Picker Modal
            if *show_model_picker.read() {
                {
                    let provider_id_for_select = active_provider.id.clone();
                    let provider_id_for_pin = active_provider.id.clone();
                    rsx! {
                        ModelPickerModal {
                            open: show_model_picker,
                            models: models.read().clone(),
                            selected_model_id: selected_model.read().clone(),
                            pinned_ids: pinned_for_provider,
                            provider_name: active_provider.name.clone(),
                            on_select: move |model_id: String| {
                                selected_model.set(model_id.clone());
                                compose_notice.set(None);
                                show_model_picker.set(false);
                                persist_selected_model(
                                    provider_id_for_select.clone(),
                                    model_id,
                                    provider_state,
                                    error,
                                    pending_provider_save_snapshot,
                                    pending_provider_save_min_event_id,
                                    pending_provider_save_action,
                                );
                            },
                            on_toggle_pin: move |model_id: String| {
                                let mut next = provider_state.read().clone();
                                let entry = next
                                    .pinned_models_by_provider
                                    .entry(provider_id_for_pin.clone())
                                    .or_default();
                                if let Some(pos) = entry.iter().position(|id| id == &model_id) {
                                    entry.remove(pos);
                                } else {
                                    entry.push(model_id);
                                }
                                persist_provider_state(
                                    next,
                                    provider_state,
                                    error,
                                    pending_provider_save_snapshot,
                                    pending_provider_save_min_event_id,
                                    pending_provider_save_action,
                                );
                            },
                        }
                    }
                }
            }

            ImageUploadDialog {
                open: show_image_upload,
                on_insert: move |data: crate::components::ImageInsertData| {
                    compose_notice.set(None);
                    pending_images.with_mut(|images| images.push(data.into()));
                },
            }
            if let Some(approval) = pending_mcp_approval.read().clone() {
                McpApprovalModal {
                    approval,
                    on_done: move |_| pending_mcp_approval.set(None),
                }
            }
        }
    }
}

#[component]
fn PpqTogglePill(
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
fn ConversationRailBody(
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
                                                    "Cancel"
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
fn ModelPickerModal(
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

    rsx! {
        Modal {
            open,
            on_close: Some(EventHandler::new(move |_| open.set(false))),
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
                        aria_label: "Close model picker",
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
fn ModelPickerRow(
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
fn PinnedContextCard(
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
fn StreamingBubble(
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

#[component]
fn PpqSetupGate(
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
                                navigator().push(Route::SettingsAi {});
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
fn RoutstrSetupGate(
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
                            navigator().push(Route::SettingsAi {});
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
fn RoutstrSetupGate(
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
                                "Cancel"
                            }
                        }
                    }
                }
                div { class: "mt-5",
                    button {
                        r#type: "button",
                        class: "rounded-lg border border-border px-4 py-2 text-sm transition hover:bg-accent cursor-pointer",
                        onclick: move |_| {
                            navigator().push(Route::SettingsAi {});
                        },
                        "Open AI Settings"
                    }
                }
            }
        }
    }
}

#[component]
fn ProviderSetupGate(provider_name: String) -> Element {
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
                            navigator().push(Route::SettingsAi {});
                        },
                        "Open AI Settings"
                    }
                }
            }
        }
    }
}

#[component]
fn EmptyState(provider_name: String, model_name: String) -> Element {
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

fn is_safe_inline_image_src(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("data:image/png;")
        || lower.starts_with("data:image/jpeg;")
        || lower.starts_with("data:image/webp;")
        || lower.starts_with("data:image/gif;")
        || lower.starts_with("blob:")
}

#[component]
fn McpApprovalModal(approval: PendingMcpApproval, on_done: EventHandler<()>) -> Element {
    let open = use_signal(|| true);
    let deny_on_close = approval.clone();
    let deny_on_click = approval.clone();
    let approve_on_click = approval.clone();
    rsx! {
        Modal {
            open,
            on_close: Some(EventHandler::new(move |_| {
                deny_on_close.resolve(false);
                on_done.call(());
            })),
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
fn MessageBubble(
    message: DisplayMessage,
    can_regenerate: bool,
    is_editing: bool,
    mut editing_text: Signal<String>,
    on_start_edit: EventHandler<MouseEvent>,
    on_cancel_edit: EventHandler<MouseEvent>,
    on_submit_edit: EventHandler<MouseEvent>,
    on_regenerate: EventHandler<MouseEvent>,
) -> Element {
    let is_user = message.role == DisplayRole::User;
    let mut reported = use_signal(|| false);
    let mut copied = use_signal(|| false);
    let mut show_thinking = use_signal(|| false);
    let mut expanded_tools = use_signal(|| false);
    let copy_source = message.content.clone();
    let msg_id = message.id.clone();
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
                        span { "Response flagged and hidden. You can switch models or providers in AI Settings." }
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
                                    "Cancel"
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
                                        let next = !*show_thinking.read();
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
                                        let next = !*expanded_tools.read();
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
                                if let Some(href) = crate::utils::validation::safe_external_href(&image.url) {
                                    a {
                                        key: "{message.id}-image-{index}",
                                        href: "{href}",
                                        target: "_blank",
                                        rel: "noreferrer noopener",
                                        class: "block overflow-hidden rounded-xl border border-border bg-background transition hover:opacity-95",
                                        img {
                                            src: "{image.url}",
                                            alt: "{image.alt}",
                                            title: "{image.title}",
                                            class: "max-h-96 w-full object-contain bg-background",
                                        }
                                    }
                                } else if is_safe_inline_image_src(&image.url) {
                                    img {
                                        key: "{message.id}-image-{index}",
                                        src: "{image.url}",
                                        alt: "{image.alt}",
                                        title: "{image.title}",
                                        class: "max-h-96 w-full object-contain bg-background rounded-xl border border-border",
                                    }
                                }
                            }
                        }
                    }

                    // Action footer (Copy + Edit on user; Copy + Regenerate + mandatory Report on assistant)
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
                                    "Copy"
                                }
                            }
                        }
                    } else if !is_user {
                        div { class: "flex items-center justify-between gap-2 pt-1.5 border-t border-border/50 text-[11px] text-muted-foreground",
                            div { class: "flex items-center gap-3",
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
                                            "Copy"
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
                            }
                            // Mandatory AI Report action (Play Store compliance)
                            button {
                                r#type: "button",
                                aria_label: "Report AI response",
                                class: "inline-flex items-center gap-1 text-muted-foreground/75 hover:text-foreground transition cursor-pointer",
                                onclick: move |_| {
                                    log::info!("User flagged AI assistant response id={}", msg_id);
                                    reported.set(true);
                                },
                                FlagIcon { class: "w-3 h-3".to_string() }
                                "Report"
                            }
                        }
                    }
                }
            }
        }
    }
}
