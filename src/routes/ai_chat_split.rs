//! AI Chat vertical route wrappers and coarse `wasm-split` boundary.
//!
//! `/ai-chat`, `QuickAiDrawer`, `AiSettingsPanel`, and `AiClientPort` dispatch
//! through a single `AI_CHAT_LOADER` split module (`module = "ai_chat"`) so
//! `nostrblue-ai-chat` stays out of first-visit `main.wasm`.

use std::sync::Once;

use dioxus::prelude::*;
use nostrblue_core::lifecycle;

use crate::components::lazy_vertical::LazyVerticalBoundary;

static AI_CHAT_CHUNK_INIT: Once = Once::new();

fn ensure_ai_chat_chunk_initialized() {
    AI_CHAT_CHUNK_INIT.call_once(|| {
        nostrblue_ai_chat::init();
        lifecycle::register_vertical_prefs_adapter(
            "ai_credentials",
            lifecycle::VerticalPrefsAdapter {
                apply_json: |val| {
                    if let Ok(state) = serde_json::from_value::<
                        nostrblue_ai_chat::stores::ai_provider_store::AiProviderState,
                    >(val)
                        && nostrblue_ai_chat::stores::ai_provider_store::has_credentials(&state)
                    {
                        nostrblue_ai_chat::stores::ai_provider_store::apply_credentials(state);
                    }
                },
                snapshot_json: || {
                    let state = nostrblue_ai_chat::stores::ai_provider_store::load_cached_provider_state()
                        .unwrap_or_default();
                    serde_json::to_value(state).ok()
                },
            },
        );
        lifecycle::register_vertical_signal_reset_hook(|| {
            *nostrblue_ai_chat::stores::ai_chat_seed_store::PENDING_AI_CHAT_PROMOTION.write() =
                None;
            nostrblue_ai_chat::services::ai_tools::clear_mcp_cache();
            nostrblue_ai_chat::stores::ai_provider_store::clear_relay_state();
        });
        lifecycle::register_vertical_legacy_sync_hook(|| {
            Box::pin(async {
                nostrblue_ai_chat::stores::ai_provider_store::sync_provider_state_from_relays()
                    .await;
            })
        });
        if lifecycle::is_main_prefs_settled()
            && *crate::stores::nostr_client::HAS_SIGNER.peek()
            && dioxus::core::Runtime::try_current().is_some()
        {
            crate::platform::spawn::spawn_forever_catch_unwind("ai_chat_chunk_legacy_sync", async {
                nostrblue_ai_chat::stores::ai_provider_store::sync_provider_state_from_relays()
                    .await;
            });
        }
    });
}

#[cfg(test)]
pub fn ensure_ai_chat_chunk_initialized_for_test() {
    ensure_ai_chat_chunk_initialized();
}

#[derive(Clone, PartialEq)]
pub enum AiChatChunkArgs {
    EnsureInit,
    Chat,
    QuickDrawer,
    SettingsPanel { headerless: bool },
}

fn render_ai_chat_chunk(args: AiChatChunkArgs) -> Element {
    ensure_ai_chat_chunk_initialized();
    match args {
        AiChatChunkArgs::EnsureInit => rsx! {},
        AiChatChunkArgs::Chat => rsx! { nostrblue_ai_chat::routes::AIChat {} },
        AiChatChunkArgs::QuickDrawer => {
            rsx! { nostrblue_ai_chat::components::quick_ai_drawer::QuickAiDrawer {} }
        }
        AiChatChunkArgs::SettingsPanel { headerless } => {
            rsx! { nostrblue_ai_chat::components::ai_settings_panel::AiSettingsPanel { headerless } }
        }
    }
}

crate::define_vertical_loader!(
    pub static AI_CHAT_LOADER: AiChatChunkArgs,
    module = "ai_chat",
    entry = render_ai_chat_chunk
);

/// Ensure the `ai_chat` split chunk is loaded and has registered `AiClientPort`.
pub async fn ensure_ai_chat_loaded() -> bool {
    if !AI_CHAT_LOADER.load().await {
        return false;
    }
    let _ = AI_CHAT_LOADER.try_call(AiChatChunkArgs::EnsureInit);
    true
}

#[component]
pub fn AIChat() -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: AI_CHAT_LOADER,
            args: AiChatChunkArgs::Chat,
            label: "AI Chat".to_string(),
        }
    }
}

#[component]
pub fn QuickAiDrawerLazy() -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: AI_CHAT_LOADER,
            args: AiChatChunkArgs::QuickDrawer,
            label: "Quick AI".to_string(),
            compact: true,
        }
    }
}

#[component]
pub fn AiSettingsPanelLazy(#[props(default = false)] headerless: bool) -> Element {
    rsx! {
        LazyVerticalBoundary {
            loader: AI_CHAT_LOADER,
            args: AiChatChunkArgs::SettingsPanel { headerless },
            label: "AI Settings".to_string(),
        }
    }
}
