//! The topic post composer's draft: one per account, kept for seven days.

use super::local_draft_store::{Draft, LocalDraftStore};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct TopicPostDraft {
    pub topic: String,
    pub content: String,
    pub saved_at: u64,
}

impl Draft for TopicPostDraft {
    fn saved_at(&self) -> u64 {
        self.saved_at
    }
}

static DRAFTS: LocalDraftStore<TopicPostDraft> = LocalDraftStore::new("topic_draft");

pub fn save_topic_draft(pubkey: &str, draft: &TopicPostDraft) {
    DRAFTS.save(&[pubkey], draft);
}

pub fn read_topic_draft(pubkey: &str) -> Option<TopicPostDraft> {
    DRAFTS.read(&[pubkey])
}

pub fn clear_topic_draft(pubkey: &str) {
    DRAFTS.clear(&[pubkey]);
}
