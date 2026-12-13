//! The note composer's draft: one per account and composer context, kept
//! for seven days.

use super::local_draft_store::{Draft, LocalDraftStore};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct NoteDraft {
    pub content: String,
    pub saved_at: u64,
    /// Pretty mention ranges for the content (backward compatible — old
    /// drafts deserialize with an empty list and stay raw-bech32).
    #[serde(default)]
    pub mentions: Vec<crate::utils::mention_ranges::MentionRange>,
}

impl Draft for NoteDraft {
    fn saved_at(&self) -> u64 {
        self.saved_at
    }
}

static DRAFTS: LocalDraftStore<NoteDraft> = LocalDraftStore::new("note_draft");

pub fn save_note_draft(pubkey: &str, context: &str, draft: &NoteDraft) {
    DRAFTS.save(&[pubkey, context], draft);
}

pub fn read_note_draft(pubkey: &str, context: &str) -> Option<NoteDraft> {
    DRAFTS.read(&[pubkey, context])
}

pub fn clear_note_draft(pubkey: &str, context: &str) {
    DRAFTS.clear(&[pubkey, context]);
}
