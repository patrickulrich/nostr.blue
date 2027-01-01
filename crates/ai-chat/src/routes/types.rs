use crate::hooks::use_stale_guard::StaleGuard;
use crate::services::ai_chat::{ChatModelKind, TokenUsage};
use crate::stores::ai_chat_store::PersistedChatState;
use std::hash::{Hash, Hasher};

#[derive(Clone, Debug, PartialEq)]
pub struct DisplayMessage {
    pub id: String,
    pub role: DisplayRole,
    pub content: String,
    pub reasoning: Option<String>,
    pub images: Vec<ChatImage>,
    pub tool_calls: Vec<ExecutedToolCall>,
    pub usage: Option<TokenUsage>,
    pub routstr_request_id: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ChatImage {
    pub url: String,
    pub alt: String,
    pub title: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayRole {
    User,
    Assistant,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExecutedToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
    pub result: String,
}

/// A single custom MCP tool invocation awaiting explicit user confirmation.
#[derive(Clone, Debug, PartialEq)]
pub struct PendingMcpToolCall {
    pub call_id: String,
    pub namespaced_name: String,
    pub server_name: String,
    pub endpoint: String,
    pub tool_name: String,
    pub arguments_pretty: String,
}

/// Component-local batch approval request for one or more custom MCP tool calls.
/// Dropping the wrapped `oneshot::Sender` (e.g. on unmount or conversation switch)
/// cancels the waiter and fails closed (denies execution).
#[derive(Clone)]
pub struct PendingMcpApproval {
    pub calls: Vec<PendingMcpToolCall>,
    pub responder: std::rc::Rc<std::cell::RefCell<Option<futures::channel::oneshot::Sender<bool>>>>,
}

impl PartialEq for PendingMcpApproval {
    fn eq(&self, other: &Self) -> bool {
        self.calls == other.calls && std::rc::Rc::ptr_eq(&self.responder, &other.responder)
    }
}

impl PendingMcpApproval {
    pub fn resolve(&self, approved: bool) {
        if let Some(tx) = self.responder.borrow_mut().take() {
            let _ = tx.send(approved);
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct FailedHistorySnapshot {
    pub snapshot_key: String,
    pub failed_at_ms: u64,
}

pub fn is_current_chat_history_request(
    generation_signal: StaleGuard,
    account_key: &str,
    captured_generation: u64,
) -> bool {
    generation_signal.current() == captured_generation
        && crate::stores::ai_chat_store::current_account_key() == account_key
}

pub fn should_suggest_image_model(
    active_model: &crate::services::ai_chat::ChatModel,
    attached_images: &[ChatImage],
    image_models_available: bool,
    text: &str,
) -> bool {
    active_model.kind != ChatModelKind::Image
        && attached_images.is_empty()
        && image_models_available
        && super::logic::looks_like_image_generation_prompt(text)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PendingProviderSaveAction {
    #[default]
    None,
    BootstrapPpq,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ModelFilterTab {
    #[default]
    All,
    Chat,
    Reasoning,
    Vision,
    Image,
}

pub fn history_save_snapshot_key(
    account_key: &str,
    persisted_state: &PersistedChatState,
    initial_loaded_state: &PersistedChatState,
) -> String {
    fn hash_state(state: &PersistedChatState) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        state.hash(&mut hasher);
        hasher.finish()
    }

    format!(
        "{}:{:016x}:{:016x}",
        account_key,
        hash_state(persisted_state),
        hash_state(initial_loaded_state),
    )
}
