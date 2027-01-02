//! Root compatibility shim over `nostrblue_core::lifecycle` Quick AI state.
//!
//! Root callers construct `AiContextPayload` with `source_route: Option<Route>`;
//! this shim converts `Route` into a zero-`Route` `RoutePath` and writes to
//! `nostrblue_core::lifecycle::ACTIVE_QUICK_AI_CONTEXT` so `main.wasm` never
//! statically links `nostrblue-ai-chat`.

use crate::routes::Route;
use nostrblue_core::RoutePath;

#[allow(unused_imports)]
pub use nostrblue_core::lifecycle::{
    close_quick_ai_payload as close_quick_ai, AiContextKind, AiQuickPrompt,
    ACTIVE_QUICK_AI_CONTEXT,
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
    nostrblue_core::lifecycle::open_quick_ai_payload(nostrblue_core::lifecycle::QuickAiPayload {
        kind: payload.kind,
        title: payload.title,
        subtitle: payload.subtitle,
        excerpt: payload.excerpt,
        system_context: payload.system_context,
        source_path: payload.source_route.map(|r| RoutePath(r.to_string())),
        suggested_prompts: payload.suggested_prompts,
        auto_prompt: payload.auto_prompt,
    });
}
