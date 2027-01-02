use crate::stores::auth_store;
use dioxus::prelude::ReadableExt;
use serde::{Deserialize, Serialize};

#[cfg(not(all(target_arch = "wasm32", feature = "web", not(feature = "native"))))]
use crate::platform::storage;

#[cfg(not(all(target_arch = "wasm32", feature = "web", not(feature = "native"))))]
const STORAGE_KEY_PREFIX: &str = "nostr_blue_ai_chat_history";
const ANONYMOUS_ACCOUNT_KEY: &str = "anonymous";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum PersistedChatRole {
    User,
    Assistant,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct PersistedToolCall {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub arguments: String,
    pub result: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct PersistedChatImage {
    pub url: String,
    #[serde(default)]
    pub alt: String,
    #[serde(default)]
    pub title: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct PersistedAiContext {
    pub kind: String,
    pub title: String,
    #[serde(default)]
    pub subtitle: Option<String>,
    #[serde(default)]
    pub excerpt: String,
    #[serde(default)]
    pub system_context: String,
    #[serde(default)]
    pub suggested_prompts: Vec<(String, String)>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct PersistedChatMessage {
    pub id: String,
    pub role: PersistedChatRole,
    pub content: String,
    #[serde(default)]
    pub reasoning: Option<String>,
    #[serde(default)]
    pub images: Vec<PersistedChatImage>,
    #[serde(default)]
    pub tool_calls: Vec<PersistedToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<crate::services::ai_chat::TokenUsage>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct PersistedConversation {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub messages: Vec<PersistedChatMessage>,
    #[serde(default)]
    pub context: Option<PersistedAiContext>,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct PersistedChatState {
    #[serde(default)]
    pub conversations: Vec<PersistedConversation>,
    #[serde(default)]
    pub active_conversation_id: Option<String>,
}

#[cfg_attr(
    not(all(target_arch = "wasm32", feature = "web", not(feature = "native"))),
    allow(dead_code)
)]
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
enum StoredChatData {
    State(PersistedChatState),
    LegacyMessages(Vec<PersistedChatMessage>),
}

#[cfg_attr(
    not(all(target_arch = "wasm32", feature = "web", not(feature = "native"))),
    allow(dead_code)
)]
impl StoredChatData {
    fn into_state(self) -> PersistedChatState {
        match self {
            Self::State(state) => state,
            Self::LegacyMessages(messages) => migrate_legacy_messages(messages),
        }
    }
}

fn migrate_legacy_messages(messages: Vec<PersistedChatMessage>) -> PersistedChatState {
    if messages.is_empty() {
        return PersistedChatState::default();
    }

    let timestamp = crate::platform::timestamp::now_millis();
    let conversation = PersistedConversation {
        id: format!("conversation-{timestamp}"),
        title: "New Chat".to_string(),
        messages,
        context: None,
        created_at_ms: timestamp,
        updated_at_ms: timestamp,
    };

    PersistedChatState {
        active_conversation_id: Some(conversation.id.clone()),
        conversations: vec![conversation],
    }
}

pub fn account_key_for_pubkey(pubkey: Option<&str>) -> String {
    pubkey
        .and_then(|value| crate::utils::nips::nip19::normalize_pubkey(value).ok())
        .unwrap_or_else(|| ANONYMOUS_ACCOUNT_KEY.to_string())
}

pub fn current_account_key() -> String {
    let current_pubkey = auth_store::AUTH_STATE.read().pubkey.clone();
    account_key_for_pubkey(current_pubkey.as_deref())
}

#[cfg(test)]
pub fn has_saved_conversation_context(state: &PersistedChatState) -> bool {
    if let Some(active_id) = state.active_conversation_id.as_deref()
        && state
            .conversations
            .iter()
            .any(|conversation| conversation.id == active_id)
        {
            return true;
        }

    !state.conversations.is_empty()
}

#[cfg(not(all(target_arch = "wasm32", feature = "web", not(feature = "native"))))]
fn storage_key(account_key: &str) -> String {
    format!("{}_{}", STORAGE_KEY_PREFIX, account_key)
}

#[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
mod web_db {
    use super::{PersistedChatState, StoredChatData};
    use crate::platform::indexeddb::IdbKvDb;
    use crate::stores::ai_web_db;
    use std::cell::RefCell;
    use std::rc::Rc;

    thread_local! {
        static AI_CHAT_DB: RefCell<Option<Rc<IdbKvDb>>> = const { RefCell::new(None) };
    }

    /// The database, opened once: a chat's history is read and written often.
    async fn get_cached_db() -> Result<Rc<IdbKvDb>, String> {
        if let Some(db) = AI_CHAT_DB.with(|cached| cached.borrow().clone()) {
            return Ok(db);
        }
        let db = Rc::new(ai_web_db::open("AI chat").await?);
        AI_CHAT_DB.with(|cached| {
            *cached.borrow_mut() = Some(db.clone());
        });
        Ok(db)
    }

    pub(super) async fn load_chat_history(account_key: &str) -> Result<PersistedChatState, String> {
        let stored = get_cached_db()
            .await?
            .get_json::<StoredChatData>(ai_web_db::STORE_CHAT_HISTORY, account_key)
            .await?;
        Ok(stored.map(StoredChatData::into_state).unwrap_or_default())
    }

    pub(super) async fn save_chat_history(account_key: &str, state: &PersistedChatState) -> Result<(), String> {
        get_cached_db()
            .await?
            .put_json(ai_web_db::STORE_CHAT_HISTORY, account_key, state)
            .await
    }

    pub(super) async fn clear_chat_history(account_key: &str) -> Result<(), String> {
        get_cached_db()
            .await?
            .delete(ai_web_db::STORE_CHAT_HISTORY, account_key)
            .await
    }
}

pub async fn load_chat_state(account_key: &str) -> Result<PersistedChatState, String> {
    #[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
    {
        return web_db::load_chat_history(account_key).await;
    }

    #[cfg(not(all(target_arch = "wasm32", feature = "web", not(feature = "native"))))]
    {
        match storage::get::<PersistedChatState>(&storage_key(account_key)) {
            Ok(state) => Ok(state),
            Err(_) => match storage::get::<Vec<PersistedChatMessage>>(&storage_key(account_key)) {
                Ok(messages) => Ok(migrate_legacy_messages(messages)),
                Err(_) => Ok(PersistedChatState::default()),
            },
        }
    }
}

pub async fn save_chat_state(account_key: &str, state: &PersistedChatState) -> Result<(), String> {
    #[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
    {
        return web_db::save_chat_history(account_key, state).await;
    }

    #[cfg(not(all(target_arch = "wasm32", feature = "web", not(feature = "native"))))]
    {
        storage::set(&storage_key(account_key), state)
    }
}

pub async fn clear_chat_state(account_key: &str) -> Result<(), String> {
    #[cfg(all(target_arch = "wasm32", feature = "web", not(feature = "native")))]
    {
        return web_db::clear_chat_history(account_key).await;
    }

    #[cfg(not(all(target_arch = "wasm32", feature = "web", not(feature = "native"))))]
    {
        storage::delete(&storage_key(account_key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_account_key_to_hex() {
        let key = account_key_for_pubkey(Some(
            "npub1xtscya34g58tk0z605fvr788k263gsu6cy9x0mhnm87echrgufzsevkk5s",
        ));
        assert_eq!(
            key,
            "32e1827635450ebb3c5a7d12c1f8e7b2b514439ac10a67eef3d9fd9c5c68e245"
        );
    }

    #[test]
    fn falls_back_to_anonymous_for_missing_pubkey() {
        assert_eq!(account_key_for_pubkey(None), "anonymous");
    }

    #[test]
    fn falls_back_to_anonymous_for_invalid_pubkey() {
        assert_eq!(account_key_for_pubkey(Some("invalid")), "anonymous");
    }

    #[test]
    fn migrates_legacy_messages_into_single_conversation() {
        let state = migrate_legacy_messages(vec![PersistedChatMessage {
            id: "msg-1".to_string(),
            role: PersistedChatRole::User,
            content: "hello".to_string(),
            reasoning: None,
            images: vec![],
            tool_calls: vec![],
            usage: None,
        }]);

        assert_eq!(state.conversations.len(), 1);
        assert_eq!(state.conversations[0].title, "New Chat");
        assert_eq!(state.conversations[0].messages.len(), 1);
        assert_eq!(
            state.active_conversation_id,
            Some(state.conversations[0].id.clone())
        );
    }

    #[test]
    fn empty_legacy_messages_migrate_to_empty_state() {
        let state = migrate_legacy_messages(Vec::new());

        assert!(state.conversations.is_empty());
        assert!(state.active_conversation_id.is_none());
    }

    #[test]
    fn saved_conversation_context_is_true_for_valid_active_conversation() {
        let state = PersistedChatState {
            active_conversation_id: Some("conversation-1".to_string()),
            conversations: vec![PersistedConversation {
                id: "conversation-1".to_string(),
                title: "New Chat".to_string(),
                messages: vec![],
                context: None,
                created_at_ms: 1,
                updated_at_ms: 1,
            }],
        };

        assert!(has_saved_conversation_context(&state));
    }

    #[test]
    fn saved_conversation_context_is_true_when_conversations_exist_without_active_id() {
        let state = PersistedChatState {
            active_conversation_id: None,
            conversations: vec![PersistedConversation {
                id: "conversation-1".to_string(),
                title: "New Chat".to_string(),
                messages: vec![],
                context: None,
                created_at_ms: 1,
                updated_at_ms: 1,
            }],
        };

        assert!(has_saved_conversation_context(&state));
    }

    #[test]
    fn saved_conversation_context_is_false_for_empty_state() {
        assert!(!has_saved_conversation_context(
            &PersistedChatState::default()
        ));
    }
}
