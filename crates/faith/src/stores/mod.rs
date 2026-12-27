pub use nostrblue_core::stores::*;

pub mod bible_store;
pub mod faith_store;
pub mod quran_store;

pub mod user_prefs {
    pub use nostrblue_core::utils::self_encrypt as encrypt;
}

#[cfg(feature = "ai_chat")]
pub mod ai_chat_seed_store {
    pub use nostrblue_core::lifecycle::{
        open_quick_ai_payload as open_quick_ai, AiContextKind, AiQuickPrompt,
        QuickAiPayload as AiContextPayload,
    };
}
