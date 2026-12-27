//! Root compatibility shim over `nostrblue_ai_chat::stores::ai_chat_seed_store`.
//!
//! Root callers construct `AiContextPayload` with `source_route: Option<Route>`;
//! this shim converts `Route` into a zero-`Route` `RoutePath` and forwards into
//! `crates/ai-chat`.

use crate::routes::Route;
use nostrblue_core::RoutePath;

#[allow(unused_imports)]
pub use nostrblue_ai_chat::stores::ai_chat_seed_store::{
    close_quick_ai, promote_quick_ai_session, take_promoted_ai_session, AiContextKind,
    AiQuickPrompt, PromotedAiSession, ACTIVE_QUICK_AI_CONTEXT, PENDING_AI_CHAT_PROMOTION,
};

#[derive(Clone, Debug, PartialEq)]
pub struct AiContextPayload {
    pub kind: AiContextKind,
    pub title: String,
    pub subtitle: Option<String>,
    pub excerpt: String,
    pub system_context: String,
    pub source_route: Option<Route>,
    pub suggested_prompts: Vec<AiQuickPrompt>,
    pub auto_prompt: Option<String>,
}

pub fn open_quick_ai(payload: AiContextPayload) {
    nostrblue_ai_chat::stores::ai_chat_seed_store::open_quick_ai(
        nostrblue_ai_chat::stores::ai_chat_seed_store::AiContextPayload {
            kind: payload.kind,
            title: payload.title,
            subtitle: payload.subtitle,
            excerpt: payload.excerpt,
            system_context: payload.system_context,
            source_path: payload.source_route.map(|r| RoutePath(r.to_string())),
            suggested_prompts: payload.suggested_prompts,
            auto_prompt: payload.auto_prompt,
        },
    );
}
