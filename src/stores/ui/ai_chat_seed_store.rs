//! Cross-app contextual AI handoff state & local `QuickAiDrawer` store.
//!
//! Any surface (Nostr notes, long-form articles, Bible/Quran scripture, Web
//! Bookmarks, Polls, Weather, etc.) can open the local [`QuickAiDrawer`]
//! without navigating away by calling [`open_quick_ai`] with a structured
//! [`AiContextPayload`]. When the user taps **"Continue in Full AI Chat"**,
//! the drawer hands its live conversation + pinned context to `/ai-chat` via
//! [`promote_quick_ai_session`].
use crate::routes::Route;
use crate::stores::ai_chat_store::{PersistedAiContext, PersistedChatMessage};
use dioxus::prelude::*;
use serde::{Deserialize, Serialize};

/// Category of surface supplying contextual grounding to AI Chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiContextKind {
    Note,
    Article,
    Bible,
    Quran,
    WebBookmark,
    Poll,
    Weather,
    CodeRepo,
    CodeFile,
    CodePullRequest,
    CodeIssue,
    CodeSnippet,
    Spec,
    Wiki,
    Publication,
    Highlight,
    Game,
    Product,
    #[allow(dead_code)]
    Custom,
}

impl AiContextKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Note => "Nostr Note",
            Self::Article => "Article",
            Self::Bible => "Bible",
            Self::Quran => "Quran",
            Self::WebBookmark => "Web Bookmark",
            Self::Poll => "Poll",
            Self::Weather => "Weather",
            Self::CodeRepo => "Repository",
            Self::CodeFile => "Source File",
            Self::CodePullRequest => "Pull Request",
            Self::CodeIssue => "Issue",
            Self::CodeSnippet => "Code Snippet",
            Self::Spec => "Protocol Spec",
            Self::Wiki => "Wiki Article",
            Self::Publication => "Publication",
            Self::Highlight => "Highlight",
            Self::Game => "Game",
            Self::Product => "Product Listing",
            Self::Custom => "Context",
        }
    }
}

/// A 1-tap contextual prompt chip offered inside `QuickAiDrawer` and pinned
/// context cards in `/ai-chat`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AiQuickPrompt {
    pub label: String,
    pub prompt: String,
}

impl AiQuickPrompt {
    pub fn new(label: impl Into<String>, prompt: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            prompt: prompt.into(),
        }
    }
}

/// Structured cross-app AI handoff payload.
///
/// Separates **user-facing Context Card fields** (`title`, `subtitle`, clean
/// `excerpt`, `source_route`) from **hidden LLM grounding** (`system_context`)
/// so the chat transcript stays clean and never injects consecutive `User`
/// boilerplate turns.
#[derive(Clone, Debug, PartialEq)]
pub struct AiContextPayload {
    pub kind: AiContextKind,
    pub title: String,
    pub subtitle: Option<String>,
    pub excerpt: String,
    pub system_context: String,
    pub source_route: Option<Route>,
    pub suggested_prompts: Vec<AiQuickPrompt>,
    /// Optional prompt to auto-run immediately when the drawer opens.
    pub auto_prompt: Option<String>,
}

impl AiContextPayload {
    /// Convert into the serializable pinned-context snapshot stored on a
    /// `PersistedConversation`.
    pub fn to_persisted(&self) -> PersistedAiContext {
        PersistedAiContext {
            kind: self.kind.label().to_string(),
            title: self.title.clone(),
            subtitle: self.subtitle.clone(),
            excerpt: self.excerpt.clone(),
            system_context: self.system_context.clone(),
            suggested_prompts: self
                .suggested_prompts
                .iter()
                .map(|p| (p.label.clone(), p.prompt.clone()))
                .collect(),
        }
    }
}

/// A live `QuickAiDrawer` thread promoted to `/ai-chat` ("Continue in Full AI Chat").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromotedAiSession {
    pub context: PersistedAiContext,
    pub messages: Vec<PersistedChatMessage>,
    pub draft_input: String,
}

/// Active context displayed in the global lazy `QuickAiDrawer`.
pub static ACTIVE_QUICK_AI_CONTEXT: GlobalSignal<Option<AiContextPayload>> =
    Signal::global(|| None);

/// One-shot session handed from `QuickAiDrawer` to `/ai-chat` on promotion.
pub static PENDING_AI_CHAT_PROMOTION: GlobalSignal<Option<PromotedAiSession>> =
    Signal::global(|| None);

/// Open the local `QuickAiDrawer` with structured context (does not navigate).
pub fn open_quick_ai(payload: AiContextPayload) {
    *ACTIVE_QUICK_AI_CONTEXT.write() = Some(payload);
}

/// Close the local `QuickAiDrawer`.
pub fn close_quick_ai() {
    *ACTIVE_QUICK_AI_CONTEXT.write() = None;
}

/// Queue a live `QuickAiDrawer` thread to be opened inside `/ai-chat`.
pub fn promote_quick_ai_session(session: PromotedAiSession) {
    *PENDING_AI_CHAT_PROMOTION.write() = Some(session);
    *ACTIVE_QUICK_AI_CONTEXT.write() = None;
}

/// Consume a pending promoted session inside `/ai-chat`.
pub fn take_promoted_ai_session() -> Option<PromotedAiSession> {
    PENDING_AI_CHAT_PROMOTION.write().take()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ai_context_payload_converts_to_persisted_context() {
        let payload = AiContextPayload {
            kind: AiContextKind::Note,
            title: "Note by Alice".to_string(),
            subtitle: Some("alice@nostr.blue".to_string()),
            excerpt: "Bitcoin fixes this.".to_string(),
            system_context: "Full note metadata and nevent1...".to_string(),
            source_route: None,
            suggested_prompts: vec![AiQuickPrompt::new("Explain", "Explain this note.")],
            auto_prompt: None,
        };
        let persisted = payload.to_persisted();
        assert_eq!(persisted.kind, "Nostr Note");
        assert_eq!(persisted.title, "Note by Alice");
        assert_eq!(persisted.subtitle.as_deref(), Some("alice@nostr.blue"));
        assert_eq!(persisted.suggested_prompts.len(), 1);
    }

    #[test]
    fn ai_context_kind_labels_cover_all_surfaces() {
        assert_eq!(AiContextKind::Note.label(), "Nostr Note");
        assert_eq!(AiContextKind::Article.label(), "Article");
        assert_eq!(AiContextKind::Bible.label(), "Bible");
        assert_eq!(AiContextKind::Quran.label(), "Quran");
        assert_eq!(AiContextKind::WebBookmark.label(), "Web Bookmark");
        assert_eq!(AiContextKind::Poll.label(), "Poll");
        assert_eq!(AiContextKind::Weather.label(), "Weather");
        assert_eq!(AiContextKind::CodeRepo.label(), "Repository");
        assert_eq!(AiContextKind::CodeFile.label(), "Source File");
        assert_eq!(AiContextKind::CodePullRequest.label(), "Pull Request");
        assert_eq!(AiContextKind::CodeIssue.label(), "Issue");
        assert_eq!(AiContextKind::CodeSnippet.label(), "Code Snippet");
        assert_eq!(AiContextKind::Spec.label(), "Protocol Spec");
        assert_eq!(AiContextKind::Wiki.label(), "Wiki Article");
        assert_eq!(AiContextKind::Publication.label(), "Publication");
    }
}
