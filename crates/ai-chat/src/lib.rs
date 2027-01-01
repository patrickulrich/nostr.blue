//! AI Chat vertical (`nostrblue-ai-chat`): `/ai-chat`, `QuickAiDrawer`,
//! provider settings (`AiSettingsPanel`, PPQ, Routstr, custom OpenAI/Anthropic/MCP),
//! Nostr/Brainstorm/MCP tool execution, and encrypted chat/provider persistence.

#![allow(non_snake_case)]

use std::sync::{Arc, Once};

use nostrblue_core::lifecycle;

pub use nostrblue_core::{error, platform, route_paths, utils};

pub mod components;
pub mod hooks;
pub mod routes;
pub mod services;
pub mod stores;

static INIT: Once = Once::new();

struct AiChatClientPort;

async fn resolve_completion_model(
    state: &stores::ai_provider_store::AiProviderState,
    provider: &stores::ai_provider_store::AiProviderConfig,
) -> String {
    if let Some(preferred) = stores::ai_provider_store::preferred_model_for_provider(state, provider)
    {
        return preferred;
    }
    if let Ok(models) = services::ai_chat::get_available_models(provider).await
        && let Some(chat_model) = models
            .into_iter()
            .find(|m| m.kind == services::ai_chat::ChatModelKind::Chat)
    {
        return chat_model.id;
    }
    stores::ai_provider_store::fallback_model_for_provider(provider).to_string()
}

impl lifecycle::AiClientPort for AiChatClientPort {
    fn is_configured(&self) -> bool {
        let state = stores::ai_provider_store::load_cached_provider_state().unwrap_or_default();
        let providers = stores::ai_provider_store::resolve_providers(&state);
        providers.iter().any(|p| !p.requires_setup())
    }

    fn complete(
        &self,
        req: lifecycle::AiPromptRequest,
    ) -> lifecycle::LocalBoxFuture<'static, Result<String, String>> {
        Box::pin(async move {
            use services::ai_chat::{
                send_chat_message, AssistantContent, AssistantContentPart, ChatCompletionRequest,
                ChatMessage, ChatMessageContent, ChatRole,
            };

            let state = stores::ai_provider_store::load_provider_state()
                .await
                .unwrap_or_default();
            let providers = stores::ai_provider_store::resolve_providers(&state);
            let provider = providers
                .iter()
                .find(|p| p.id == state.selected_provider_id && !p.requires_setup())
                .or_else(|| providers.iter().find(|p| !p.requires_setup()))
                .ok_or("Configure an AI provider key in Settings → AI first.")?;

            let model = resolve_completion_model(&state, provider).await;
            let mut messages = Vec::with_capacity(2);
            if let Some(sys) = req.system_prompt
                && !sys.trim().is_empty()
            {
                messages.push(ChatMessage {
                    role: ChatRole::System,
                    content: ChatMessageContent::Text(sys),
                    tool_call_id: None,
                    tool_calls: None,
                });
            }
            messages.push(ChatMessage {
                role: ChatRole::User,
                content: ChatMessageContent::Text(req.user_prompt),
                tool_call_id: None,
                tool_calls: None,
            });
            let chat_req = ChatCompletionRequest::new(model, messages, None);
            let resp = send_chat_message(provider, &chat_req).await?;
            resp.choices
                .first()
                .and_then(|c| c.message.content.as_ref())
                .map(|content| match content {
                    AssistantContent::Text(t) => t.clone(),
                    AssistantContent::Parts(parts) => parts
                        .iter()
                        .filter_map(|p| match p {
                            AssistantContentPart::Text { text } => Some(text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n"),
                })
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| "Empty AI response".to_string())
        })
    }

    fn open_quick_drawer(&self, context_title: String, initial_prompt: String) {
        stores::ai_chat_seed_store::open_quick_ai(
            stores::ai_chat_seed_store::AiContextPayload {
                kind: lifecycle::AiContextKind::Custom,
                title: context_title,
                subtitle: None,
                excerpt: String::new(),
                system_context: String::new(),
                source_path: None,
                suggested_prompts: Vec::new(),
                auto_prompt: Some(initial_prompt),
            },
        );
    }
}

/// Idempotently register `nostrblue-ai-chat`'s runtime hooks (`QuickAiOpener`,
/// `AiClientPort`, session/logout cleanup) with `nostrblue-core`.
pub fn init() {
    INIT.call_once(|| {
        lifecycle::register_ai_client_port(Arc::new(AiChatClientPort));
        lifecycle::register_quick_ai_opener(|payload| {
            stores::ai_chat_seed_store::open_quick_ai(
                stores::ai_chat_seed_store::AiContextPayload {
                    kind: payload.kind,
                    title: payload.title,
                    subtitle: payload.subtitle,
                    excerpt: payload.excerpt,
                    system_context: payload.system_context,
                    source_path: payload.source_path,
                    suggested_prompts: payload.suggested_prompts,
                    auto_prompt: payload.auto_prompt,
                },
            );
        });
        lifecycle::register_session_clear_hook(stores::ai_provider_store::clear_relay_state);
        lifecycle::register_post_logout_async_hook(|outgoing_pubkey| {
            Box::pin(async move {
                #[cfg(feature = "direct_digital_payments")]
                stores::ai_provider_store::clear_pending_ppq_invoice_for_pubkey(
                    outgoing_pubkey.as_deref(),
                );
                let key =
                    stores::ai_chat_store::account_key_for_pubkey(outgoing_pubkey.as_deref());
                components::ai_report_modal::clear_ai_reports_for_account(&key);
                stores::ai_chat_store::clear_chat_state(&key)
                    .await
                    .map_err(|e| format!("Failed to clear AI chat history during logout: {e}"))
            })
        });
    });
}
