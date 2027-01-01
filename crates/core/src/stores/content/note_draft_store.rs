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

/// Persisted Composer Power Tools metadata paired with a local note draft
/// (kept separate from [`NoteDraft`] so existing `NoteDraft` struct literals remain
/// backward-compatible across all composers).
#[derive(Serialize, Deserialize, Clone, Default, PartialEq, Eq)]
pub struct NotePowerToolsDraft {
    #[serde(default)]
    pub subject: String,
    #[serde(default)]
    pub geohash: String,
    #[serde(default)]
    pub geohash_precision: usize,
    #[serde(default)]
    pub expiration_preset: String,
    #[serde(default)]
    pub expiration_custom_hours: String,
    #[serde(default)]
    pub pow_difficulty: u8,
    #[serde(default)]
    pub cloud_draft_id: Option<String>,
    pub saved_at: u64,
}

impl Draft for NotePowerToolsDraft {
    fn saved_at(&self) -> u64 {
        self.saved_at
    }
}

static POWER_TOOLS_DRAFTS: LocalDraftStore<NotePowerToolsDraft> =
    LocalDraftStore::new("note_power_tools_draft");

pub fn save_note_power_tools(pubkey: &str, context: &str, draft: &NotePowerToolsDraft) {
    POWER_TOOLS_DRAFTS.save(&[pubkey, context], draft);
}

pub fn read_note_power_tools(pubkey: &str, context: &str) -> Option<NotePowerToolsDraft> {
    POWER_TOOLS_DRAFTS.read(&[pubkey, context])
}

pub fn clear_note_power_tools(pubkey: &str, context: &str) {
    POWER_TOOLS_DRAFTS.clear(&[pubkey, context]);
}
