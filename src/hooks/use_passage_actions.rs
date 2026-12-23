//! What a reader does with a passage it has selected: share it, ask the AI
//! about it locally in `QuickAiDrawer`, or highlight it.

use crate::components::ShareTarget;
#[cfg(feature = "ai_chat")]
use crate::stores::ai_chat_seed_store::{open_quick_ai, AiContextPayload};
use dioxus::prelude::*;

/// The actions a reader performs over a selected scripture passage.
#[derive(Clone, Copy)]
pub struct PassageActions {
    /// The passage being shared.
    share_target: Signal<Option<ShareTarget>>,
    /// The passage to highlight — its text and its reference — while the
    /// dialog that asks for a comment is open.
    highlight_request: Signal<Option<(String, String)>>,
    /// How the last highlight went, for as long as its note shows.
    feedback: Signal<Option<(bool, String)>>,
}

impl PartialEq for PassageActions {
    fn eq(&self, other: &Self) -> bool {
        self.share_target == other.share_target
            && self.highlight_request == other.highlight_request
            && self.feedback == other.feedback
    }
}

impl PassageActions {
    /// The passage being shared, while its dialog is open.
    pub fn share_target(&self) -> Option<ShareTarget> {
        self.share_target.read().clone()
    }

    /// The passage to highlight (its text, its reference), while its
    /// dialog is open.
    pub fn highlight_request(&self) -> Option<(String, String)> {
        self.highlight_request.read().clone()
    }

    /// How the last highlight went, while its note shows.
    pub fn feedback(&self) -> Option<(bool, String)> {
        self.feedback.read().clone()
    }

    /// Share `target`.
    pub fn share(mut self, target: ShareTarget) {
        self.share_target.set(Some(target));
    }

    pub fn close_share(mut self) {
        self.share_target.set(None);
    }

    /// Open the local `QuickAiDrawer` directly over the current reader view
    /// with structured scripture context (no navigation loss, no confirm modal).
    #[cfg(feature = "ai_chat")]
    pub fn ask_ai_context(&self, payload: AiContextPayload) {
        open_quick_ai(payload);
    }

    /// Highlight `text` under `reference`: the dialog that asks for a
    /// comment opens.
    #[allow(dead_code)]
    pub fn highlight(mut self, text: String, reference: String) {
        self.highlight_request.set(Some((text, reference)));
    }

    /// Take the passage to highlight, as its dialog was confirmed.
    #[allow(dead_code)]
    pub fn take_highlight(mut self) -> Option<(String, String)> {
        self.highlight_request.take()
    }

    pub fn close_highlight(mut self) {
        self.highlight_request.set(None);
    }

    /// Say how a highlight went: the note stays two seconds for one that
    /// was saved, four for one that was not.
    #[allow(dead_code)]
    pub fn highlight_outcome(mut self, outcome: Result<(), String>) {
        let (saved, message, shown_for_ms) = match outcome {
            Ok(()) => (true, "Highlight saved".to_string(), 2000),
            Err(e) => {
                log::error!("Failed to create highlight: {}", e);
                (false, format!("Failed: {e}"), 4000)
            }
        };
        self.feedback.set(Some((saved, message)));
        let mut feedback = self.feedback;
        spawn(async move {
            crate::platform::timer::sleep_ms(shown_for_ms).await;
            feedback.set(None);
        });
    }
}

/// The actions over a selection, and their state.
pub fn use_passage_actions() -> PassageActions {
    PassageActions {
        share_target: use_signal(|| None),
        highlight_request: use_signal(|| None),
        feedback: use_signal(|| None),
    }
}
