//! What a reader does with a passage it has selected: share it, ask the AI
//! about it, highlight it. The state of the three lives here, and so do the
//! answers their dialogs get; a reader supplies only how its highlight is
//! published.

use crate::components::ShareTarget;
use crate::routes::Route;
use crate::stores::ai_chat_seed_store::{queue_ai_chat_seed, AiChatSeedPayload};
use crate::stores::ai_chat_store;
use dioxus::prelude::*;

/// The three things a reader does with a passage, and what each keeps
/// while its dialog is open.
#[derive(Clone, Copy)]
pub struct PassageActions {
    navigator: dioxus::router::Navigator,
    /// The passage being shared.
    share_target: Signal<Option<ShareTarget>>,
    /// The AI chat question put to the reader, while it awaits an answer.
    ai_question: Signal<Option<AiChatSeedPayload>>,
    /// The passage to highlight — its text and its reference — while the
    /// dialog that asks for a comment is open.
    highlight_request: Signal<Option<(String, String)>>,
    /// How the last highlight went, for as long as its note shows.
    feedback: Signal<Option<(bool, String)>>,
}

impl PartialEq for PassageActions {
    fn eq(&self, other: &Self) -> bool {
        self.share_target == other.share_target
            && self.ai_question == other.ai_question
            && self.highlight_request == other.highlight_request
            && self.feedback == other.feedback
    }
}

impl PassageActions {
    /// The passage being shared, while its dialog is open.
    pub fn share_target(&self) -> Option<ShareTarget> {
        self.share_target.read().clone()
    }

    /// The AI chat question put to the reader, while it awaits an answer.
    pub fn ai_question(&self) -> Option<AiChatSeedPayload> {
        self.ai_question.read().clone()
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

    /// Ask the AI about a passage: `message` is what it is given, under
    /// `reference`, on the reader's behalf (`source`). A saved conversation
    /// is not replaced unasked: when there is one, the question goes to the
    /// reader instead, and [`Self::answer_ai`] carries it on.
    pub fn ask_ai(&self, source: &'static str, reference: String, message: String) {
        let mut ai_question = self.ai_question;
        let navigator = self.navigator;
        spawn(async move {
            let payload = AiChatSeedPayload {
                source: source.to_string(),
                title_hint: Some(reference),
                message,
            };
            let account_key = ai_chat_store::current_account_key();
            match ai_chat_store::load_chat_state(&account_key).await {
                Ok(state) if ai_chat_store::has_saved_conversation_context(&state) => {
                    ai_question.set(Some(payload));
                }
                Ok(_) => {
                    queue_ai_chat_seed(payload);
                    navigator.push(Route::AIChat {});
                }
                Err(err) => {
                    log::warn!("Failed to load AI chat state before the {source} seed: {err}");
                    queue_ai_chat_seed(payload);
                    navigator.push(Route::AIChat {});
                }
            }
        });
    }

    /// The reader's answer to "start a new chat?": a yes opens the chat
    /// with the passage; either way the question is gone.
    pub fn answer_ai(mut self, start_new_chat: bool) {
        let question = self.ai_question.take().filter(|_| start_new_chat);
        if let Some(payload) = question {
            queue_ai_chat_seed(payload);
            self.navigator.push(Route::AIChat {});
        }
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
        navigator: navigator(),
        share_target: use_signal(|| None),
        ai_question: use_signal(|| None),
        highlight_request: use_signal(|| None),
        feedback: use_signal(|| None),
    }
}
