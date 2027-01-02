//! Cross-app contextual AI handoff state & local `QuickAiDrawer` store.
//!
//! Any surface (Nostr notes, long-form articles, Bible/Quran scripture, Web
//! Bookmarks, Polls, Weather, etc.) can open the local [`QuickAiDrawer`]
//! without navigating away by calling [`open_quick_ai`] with a structured
//! [`AiContextPayload`]. When the user taps **"Continue in Full AI Chat"**,
//! the drawer hands its live conversation + pinned context to `/ai-chat` via
//! [`promote_quick_ai_session`].
use crate::stores::ai_chat_store::{PersistedAiContext, PersistedChatMessage};
use dioxus::prelude::*;
pub use nostrblue_core::lifecycle::{
    close_quick_ai_payload as close_quick_ai, open_quick_ai_payload as open_quick_ai,
    AiContextKind, AiQuickPrompt, QuickAiPayload as AiContextPayload, ACTIVE_QUICK_AI_CONTEXT,
};

/// Convert an [`AiContextPayload`] into the serializable pinned-context snapshot
/// stored on a `PersistedConversation`.
pub fn payload_to_persisted(payload: &AiContextPayload) -> PersistedAiContext {
    PersistedAiContext {
        kind: payload.kind.label().to_string(),
        title: payload.title.clone(),
        subtitle: payload.subtitle.clone(),
        excerpt: payload.excerpt.clone(),
        system_context: payload.system_context.clone(),
        suggested_prompts: payload
            .suggested_prompts
            .iter()
            .map(|p| (p.label.clone(), p.prompt.clone()))
            .collect(),
    }
}

/// A live `QuickAiDrawer` thread promoted to `/ai-chat` ("Continue in Full AI Chat").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromotedAiSession {
    pub context: PersistedAiContext,
    pub messages: Vec<PersistedChatMessage>,
    pub draft_input: String,
}

/// One-shot session handed from `QuickAiDrawer` to `/ai-chat` on promotion.
pub static PENDING_AI_CHAT_PROMOTION: GlobalSignal<Option<PromotedAiSession>> =
    Signal::global(|| None);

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
            source_path: None,
            suggested_prompts: vec![AiQuickPrompt::new("Explain", "Explain this note.")],
            auto_prompt: None,
        };
        let persisted = payload_to_persisted(&payload);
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
