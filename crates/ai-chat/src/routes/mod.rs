mod components;
mod logic;
#[cfg(test)]
mod tests;
mod types;

use crate::components::ai_report_modal::{AiReportModal, AiReportSubmission};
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
use crate::route_paths;
use nostrblue_shared_ui::MobileMenuAvatarTrigger;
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
    self, ppq_provider, resolve_providers, routstr_provider, AiProviderConfig, AiProviderKind,
    AiProviderState, PpqAccountState, PROVIDER_STATE_SAVE_EVENT,
};
use crate::stores::nostr_client;
use crate::utils::markdown::render_markdown_no_images;
use dioxus::document;
use dioxus::prelude::*;
use nostrblue_core::stores::ui::i18n::tr;
use nostrblue_core::prefs_types::Nip78LoadState;

pub(crate) use logic::{trim_api_messages_to_budget, wrap_attached_context};
use logic::*;
use types::*;
use components::*;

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
    let mut loading = use_signal(|| false);
    let mut streaming_text = use_signal(String::new);
    let mut streaming_reasoning = use_signal(String::new);
    let mut streaming_tool_status = use_signal(|| None::<String>);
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
    let mut thread_search = use_signal(String::new);
    let mut editing_conversation_id = use_signal(|| None::<String>);
    let mut editing_conversation_title = use_signal(String::new);
    let mut confirm_delete_conversation_id = use_signal(|| None::<String>);
    let mut editing_msg_id = use_signal(|| None::<String>);
    let mut editing_msg_text = use_signal(String::new);
    let mut provider_state = use_signal(AiProviderState::default);
    let mut providers = use_signal(|| resolve_providers(&AiProviderState::default()));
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
    let mut last_account_key = use_signal(ai_chat_store::current_account_key);
    let mut last_nip78_state = use_signal(|| ai_provider_store::AI_PROVIDER_STATE.peek().clone());
    let provider_state_load_guard = use_stale_guard();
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

    // Load provider state on mount and after account switch / NIP-78 hydration
    use_effect(move || {
        if !AI_CHAT_PROVIDER_PERSISTENCE_ENABLED {
            provider_state_loaded.set(true);
            return;
        }
        if *provider_state_loaded.read() || *provider_state_loading.peek() {
            return;
        }
        let stamp = provider_state_load_guard.bump();
        let session_gen = crate::stores::auth_store::session_generation();
        provider_state_loading.set(true);
        spawn(async move {
            let outcome = ai_provider_store::load_provider_state().await;
            if provider_state_load_guard.is_stale(stamp)
                || !crate::stores::auth_store::session_current(session_gen)
            {
                return;
            }
            match outcome {
                Ok(mut loaded_state) => {
                    let resolved = resolve_providers(&loaded_state);
                    ai_provider_store::normalize_selected_provider_id(&mut loaded_state, &resolved);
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
        if !crate::stores::auth_store::session_current(event.session_gen) {
            return;
        }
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

    // Reset ALL local provider & chat state when active Nostr account changes
    // in-place, and reload provider credentials when NIP-78 hydrates or resets.
    use_effect(move || {
        let account_key = ai_chat_store::current_account_key();
        let nip78_state = ai_provider_store::AI_PROVIDER_STATE.read().clone();
        if *last_account_key.peek() != account_key {
            last_account_key.set(account_key);
            last_nip78_state.set(nip78_state);
            if let Some(h) = cancel_handle.write().take() {
                h.cancel();
            }
            let pending = pending_mcp_approval.write().take();
            if let Some(approval) = pending {
                approval.resolve(false);
            }
            // Immediately wipe prior account's AI credentials, providers, models & balance
            let default_state = AiProviderState::default();
            providers.set(resolve_providers(&default_state));
            provider_state.set(default_state);
            provider_state_loaded.set(false);
            provider_state_loading.set(false);
            provider_state_load_guard.bump();
            models.set(Vec::new());
            selected_model.set(String::new());
            provider_models_generation.bump();
            balance_label.set(None);
            balance_loading.set(false);
            balance_generation.bump();
            ppq_bootstrap_loading.set(false);
            pending_provider_save_snapshot.set(None);
            pending_provider_save_action.set(PendingProviderSaveAction::None);

            // Wipe chat history & transient compose/modal/streaming state
            loading.set(false);
            streaming_text.set(String::new());
            streaming_reasoning.set(String::new());
            streaming_tool_status.set(None);
            messages.set(Vec::new());
            conversations.set(Vec::new());
            active_conversation_id.set(None);
            input.set(String::new());
            pending_images.set(Vec::new());
            thread_search.set(String::new());
            error.set(None);
            compose_notice.set(None);
            show_provider_menu.set(false);
            show_model_picker.set(false);
            show_image_upload.set(false);
            editing_msg_id.set(None);
            editing_msg_text.set(String::new());
            chat_history_loaded.set(false);
            chat_history_loading.set(false);
            persisted_messages_dirty.set(false);
            persisted_messages_failed_snapshot.set(None);
            persisted_messages_save_generation.bump();
            failed_snapshot_retry_generation.bump();
            initial_loaded_state.set(PersistedChatState::default());
            show_conversation_sheet.set(false);
            editing_conversation_id.set(None);
            editing_conversation_title.set(String::new());
            confirm_delete_conversation_id.set(None);
            if AI_CHAT_HISTORY_LOAD_ENABLED || AI_CHAT_HISTORY_SAVE_ENABLED {
                chat_history_generation.bump();
            }
            return;
        }

        let nip78_changed = *last_nip78_state.peek() != nip78_state;
        let has_pending = ai_provider_store::has_pending_relay_state();
        if nip78_changed || has_pending {
            let should_reload = matches!(
                nip78_state,
                Nip78LoadState::Loaded | Nip78LoadState::LoadedDefaults
            ) || has_pending;
            last_nip78_state.set(nip78_state);
            if should_reload {
                provider_state_load_guard.bump();
                provider_state_loading.set(false);
                provider_state_loaded.set(false);
            }
        }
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

        let session_gen = crate::stores::auth_store::session_generation();
        chat_history_loading.set(true);
        spawn(async move {
            match ai_chat_store::load_chat_state(&account_key).await {
                Ok(state) => {
                    if !crate::stores::auth_store::session_current(session_gen)
                        || !is_current_chat_history_request(
                            chat_history_generation,
                            &account_key,
                            generation,
                        )
                    {
                        return;
                    }
                    if *persisted_messages_dirty.peek() || !messages.peek().is_empty() {
                        if crate::stores::auth_store::session_current(session_gen)
                            && is_current_chat_history_request(
                                chat_history_generation,
                                &account_key,
                                generation,
                            )
                        {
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
                    if !crate::stores::auth_store::session_current(session_gen)
                        || !is_current_chat_history_request(
                            chat_history_generation,
                            &account_key,
                            generation,
                        )
                    {
                        return;
                    }
                    error.set(Some(e));
                }
            }
            if crate::stores::auth_store::session_current(session_gen)
                && is_current_chat_history_request(
                    chat_history_generation,
                    &account_key,
                    generation,
                )
            {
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
        let session_gen = crate::stores::auth_store::session_generation();
        persisted_messages_save_in_flight_signal.set(true);
        spawn(async move {
            const MAX_SAVE_ATTEMPTS: u32 = 4;

            for attempt in 0..MAX_SAVE_ATTEMPTS {
                if !crate::stores::auth_store::session_current(session_gen)
                    || persisted_messages_save_generation_signal.is_stale(generation)
                    || chat_history_generation_signal.is_stale(chat_generation)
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
                        if crate::stores::auth_store::session_current(session_gen)
                            && !persisted_messages_save_generation_signal.is_stale(generation)
                            && !chat_history_generation_signal.is_stale(chat_generation)
                            && ai_chat_store::current_account_key() == account_key
                        {
                            let latest_persisted_state = persisted_state_signal.peek().clone();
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
                            if crate::stores::auth_store::session_current(session_gen)
                                && !persisted_messages_save_generation_signal.is_stale(generation)
                                && !chat_history_generation_signal.is_stale(chat_generation)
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
        let session_gen = crate::stores::auth_store::session_generation();
        spawn(async move {
            let Some(provider) = available_providers
                .into_iter()
                .find(|provider| provider.id == selected_provider_id)
            else {
                models.set(Vec::new());
                selected_model.set(String::new());
                error.set(None);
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
                    if provider_models_generation.is_stale(local_generation)
                        || !crate::stores::auth_store::session_current(session_gen)
                        || provider_state.peek().selected_provider_id != provider.id
                    {
                        return;
                    }
                    let saved_model = provider_state
                        .peek()
                        .selected_model_by_provider
                        .get(&provider.id)
                        .cloned();
                    let next_model = resolve_selected_model(
                        &selected_model.peek(),
                        saved_model.as_deref(),
                        &available_models,
                    );

                    if provider_models_generation.is_stale(local_generation)
                        || !crate::stores::auth_store::session_current(session_gen)
                        || provider_state.peek().selected_provider_id != provider.id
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
                    if provider_models_generation.is_stale(local_generation)
                        || !crate::stores::auth_store::session_current(session_gen)
                        || provider_state.peek().selected_provider_id != provider.id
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
        let session_gen = crate::stores::auth_store::session_generation();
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
            if !balance_generation.is_stale(stamp)
                && crate::stores::auth_store::session_current(session_gen)
            {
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
    let needs_setup = active_provider
        .as_ref()
        .is_none_or(AiProviderConfig::requires_setup);
    let active_provider_id = active_provider
        .as_ref()
        .map(|p| p.id.clone())
        .unwrap_or_default();
    let active_provider_name = active_provider
        .as_ref()
        .map(|p| p.name.clone())
        .unwrap_or_else(|| "Choose Provider".to_string());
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
    let is_ppq_active = active_provider
        .as_ref()
        .is_some_and(|p| p.provider_kind == AiProviderKind::Ppq);
    let ppq_opts = current_state_snapshot.ppq_options.clone();
    let pinned_for_provider = current_state_snapshot
        .pinned_models_by_provider
        .get(&active_provider_id)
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
                            {tr("ai.new_chat")}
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
                                span { class: "max-w-[92px] truncate", "{active_provider_name}" }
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
                                                let is_cur = prov.id == active_provider_id;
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
                                                            let mut next = provider_state.peek().clone();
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
                                                navigator().push(route_paths::settings_ai());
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
                                    onclick: move |_| refresh_balance(provider_state.peek().clone()),
                                    RefreshIcon { class: if *balance_loading.read() { "w-3 h-3 animate-spin".to_string() } else { "w-3 h-3".to_string() } }
                                }
                            }
                        }
                        button {
                            r#type: "button",
                            title: "{tr(\"ai.new_chat\")}",
                            aria_label: "{tr(\"ai.new_chat\")}",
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
                                navigator().push(route_paths::settings_ai());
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
                                {tr("ai.new_chat")}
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
                                match active_provider.as_ref() {
                                    None => rsx! { ByokSetupGate {} },
                                    Some(prov) if prov.id == ppq_provider(None).id => rsx! {
                                        PpqSetupGate {
                                            loading: ppq_bootstrap_loading,
                                            on_create_account: move |_| {
                                                if *ppq_bootstrap_loading.peek() {
                                                    return;
                                                }
                                                let session_gen = crate::stores::auth_store::session_generation();
                                                let load_stamp = provider_state_load_guard.current();
                                                ppq_bootstrap_loading.set(true);
                                                error.set(None);
                                                spawn(async move {
                                                    match ppq::create_account().await {
                                                        Ok(account) => {
                                                            if !crate::stores::auth_store::session_current(session_gen)
                                                                || provider_state_load_guard.is_stale(load_stamp)
                                                            {
                                                                return;
                                                            }
                                                            let mut next_state = provider_state.peek().clone();
                                                            next_state.selected_provider_id = ppq_provider(None).id;
                                                            next_state.ppq_account = Some(PpqAccountState {
                                                                credit_id: account.credit_id,
                                                                api_key: account.api_key,
                                                                managed_api_key: None,
                                                                active_api_key_id: None,
                                                            });
                                                            if let Err(err) = ai_provider_store::cache_provider_state_for_session(&next_state, session_gen) {
                                                                error.set(Some(err));
                                                                ppq_bootstrap_loading.set(false);
                                                                return;
                                                            }
                                                            providers.set(resolve_providers(&next_state));
                                                            provider_state.set(next_state.clone());
                                                            pending_provider_save_snapshot.set(Some(next_state.clone()));
                                                            pending_provider_save_min_event_id.set(
                                                                PROVIDER_STATE_SAVE_EVENT
                                                                    .peek()
                                                                    .as_ref()
                                                                    .map(|e| e.event_id)
                                                                    .unwrap_or(0),
                                                            );
                                                            pending_provider_save_action.set(PendingProviderSaveAction::BootstrapPpq);
                                                            ai_provider_store::schedule_provider_state_save_for_session(next_state, session_gen);
                                                        }
                                                        Err(err) => {
                                                            if crate::stores::auth_store::session_current(session_gen)
                                                                && !provider_state_load_guard.is_stale(load_stamp)
                                                            {
                                                                error.set(Some(err));
                                                                ppq_bootstrap_loading.set(false);
                                                            }
                                                        }
                                                    }
                                                });
                                            },
                                            on_import_account: move |account: PpqAccountState| {
                                                let session_gen = crate::stores::auth_store::session_generation();
                                                let mut next_state = provider_state.peek().clone();
                                                next_state.selected_provider_id = ppq_provider(None).id;
                                                next_state.ppq_account = Some(account);
                                                if let Err(err) = ai_provider_store::cache_provider_state_for_session(&next_state, session_gen) {
                                                    error.set(Some(err));
                                                    return;
                                                }
                                                providers.set(resolve_providers(&next_state));
                                                provider_state.set(next_state.clone());
                                                pending_provider_save_snapshot.set(Some(next_state.clone()));
                                                pending_provider_save_min_event_id.set(
                                                    PROVIDER_STATE_SAVE_EVENT
                                                        .peek()
                                                        .as_ref()
                                                        .map(|e| e.event_id)
                                                        .unwrap_or(0),
                                                );
                                                ai_provider_store::schedule_provider_state_save_for_session(next_state, session_gen);
                                            },
                                        }
                                    },
                                    Some(prov) if prov.id == routstr_provider(None).id => rsx! {
                                        RoutstrSetupGate {
                                            base_url: current_state_snapshot.routstr_base_url.clone(),
                                            on_key_received: move |api_key: String| {
                                                let session_gen = crate::stores::auth_store::session_generation();
                                                let mut next_state = provider_state.peek().clone();
                                                next_state.selected_provider_id = routstr_provider(None).id;
                                                next_state.routstr_api_key = Some(api_key);
                                                if let Err(err) = ai_provider_store::cache_provider_state_for_session(&next_state, session_gen) {
                                                    error.set(Some(err));
                                                    return;
                                                }
                                                providers.set(resolve_providers(&next_state));
                                                provider_state.set(next_state.clone());
                                                pending_provider_save_snapshot.set(Some(next_state.clone()));
                                                pending_provider_save_min_event_id.set(
                                                    PROVIDER_STATE_SAVE_EVENT
                                                        .peek()
                                                        .as_ref()
                                                        .map(|e| e.event_id)
                                                        .unwrap_or(0),
                                                );
                                                ai_provider_store::schedule_provider_state_save_for_session(next_state, session_gen);
                                            },
                                        }
                                    },
                                    Some(prov) => rsx! {
                                        ProviderSetupGate { provider_name: prov.name.clone() }
                                    },
                                }
                            } else {
                                // Pinned Context Card (if conversation was promoted or seeded)
                                if let Some(ctx) = active_pinned_context.as_ref() {
                                    PinnedContextCard {
                                        context: ctx.clone(),
                                        show_chips: messages.read().is_empty() && !*loading.read(),
                                        disabled: selected_model.read().is_empty() || *loading.read(),
                                        on_pick_prompt: move |prompt: String| {
                                            let Some(prov) = provider_for_chips.clone() else {
                                                return;
                                            };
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
                                                prov,
                                                provider_state.peek().clone(),
                                                false,
                                            );
                                        },
                                    }
                                }

                                if messages.read().is_empty() && active_pinned_context.is_none() {
                                    EmptyState {
                                        provider_name: active_provider_name.clone(),
                                        model_name: active_model_label.clone(),
                                    }
                                } else {
                                    {
                                        let msg_list = messages.read().clone();
                                        let last_idx = msg_list.len().saturating_sub(1);
                                        let current_model_id = selected_model.read().clone();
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
                                                            provider_name: active_provider_name.clone(),
                                                            model_id: current_model_id.clone(),
                                                            on_start_edit: move |_| {
                                                                editing_msg_id.set(Some(msg_id_for_edit.clone()));
                                                                editing_msg_text.set(msg_content_for_edit.clone());
                                                            },
                                                            on_cancel_edit: move |_| {
                                                                editing_msg_id.set(None);
                                                                editing_msg_text.set(String::new());
                                                            },
                                                            on_submit_edit: move |_| {
                                                                let Some(prov) = prov_edit.clone() else {
                                                                    return;
                                                                };
                                                                let edited = editing_msg_text.peek().trim().to_string();
                                                                if edited.is_empty() || *loading.peek() {
                                                                    return;
                                                                }
                                                                let mut trimmed_msgs: Vec<DisplayMessage> =
                                                                    messages.peek().iter().take(idx).cloned().collect();
                                                                if let Some(orig) = messages.peek().get(idx) {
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
                                                                    prov,
                                                                    provider_state.peek().clone(),
                                                                    true,
                                                                );
                                                            },
                                                            on_regenerate: move |_| {
                                                                let Some(prov) = prov_regen.clone() else {
                                                                    return;
                                                                };
                                                                if *loading.peek() {
                                                                    return;
                                                                }
                                                                let mut next = messages.peek().clone();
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
                                                                    prov,
                                                                    provider_state.peek().clone(),
                                                                    true,
                                                                );
                                                            },
                                                            on_remove_message: move |remove_id: String| {
                                                                messages.with_mut(|list| {
                                                                    list.retain(|m| m.id != remove_id);
                                                                });
                                                                persisted_messages_dirty.set(true);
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
                                            let mut next = provider_state.peek().clone();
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
                                            let mut next = provider_state.peek().clone();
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
                                            let mut next = provider_state.peek().clone();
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
                                            let mut next = provider_state.peek().clone();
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
                                            let Some(prov) = provider_for_keydown.clone() else {
                                                return;
                                            };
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
                                                prov,
                                                provider_state.peek().clone(),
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
                                            aria_label: "{tr(\"ai.send_message\")}",
                                            title: "{tr(\"ai.send_message\")}",
                                            class: if !can_submit || selected_model.read().is_empty() || needs_setup {
                                                "inline-flex h-9 w-9 items-center justify-center rounded-xl bg-muted text-muted-foreground cursor-not-allowed"
                                            } else {
                                                "inline-flex h-9 w-9 items-center justify-center rounded-xl bg-primary text-primary-foreground transition hover:bg-primary/90 cursor-pointer"
                                            },
                                            disabled: !can_submit || selected_model.read().is_empty() || needs_setup,
                                            onclick: move |_| {
                                                let Some(prov) = provider_for_click.clone() else {
                                                    return;
                                                };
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
                                                    prov,
                                                    provider_state.peek().clone(),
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
            if *show_model_picker.read()
                && let Some(ref active_prov) = active_provider
            {
                {
                    let provider_id_for_select = active_prov.id.clone();
                    let provider_id_for_pin = active_prov.id.clone();
                    rsx! {
                        ModelPickerModal {
                            open: show_model_picker,
                            models: models.read().clone(),
                            selected_model_id: selected_model.read().clone(),
                            pinned_ids: pinned_for_provider,
                            provider_name: active_prov.name.clone(),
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
                                let mut next = provider_state.peek().clone();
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

