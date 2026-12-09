//! The calendar event form's draft: one per account, kept for seven days.

use super::local_draft_store::{Draft, LocalDraftStore};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Default)]
pub struct CalendarEventDraft {
    pub title: String,
    pub summary: String,
    pub content: String,
    pub event_type: String,
    pub start_date: String,
    pub start_time: String,
    pub end_date: String,
    pub end_time: String,
    pub location: String,
    pub locations: Vec<String>,
    pub image_url: String,
    pub hashtags_input: String,
    pub timezone: String,
    pub participants: Vec<(String, String, String)>,
    pub saved_at: u64,
}

impl Draft for CalendarEventDraft {
    fn saved_at(&self) -> u64 {
        self.saved_at
    }
}

static DRAFTS: LocalDraftStore<CalendarEventDraft> = LocalDraftStore::new("calendar_event_draft");

pub fn save_calendar_draft(pubkey: &str, draft: &CalendarEventDraft) {
    DRAFTS.save(&[pubkey], draft);
}

pub fn read_calendar_draft(pubkey: &str) -> Option<CalendarEventDraft> {
    DRAFTS.read(&[pubkey])
}

pub fn clear_calendar_draft(pubkey: &str) {
    DRAFTS.clear(&[pubkey]);
}
