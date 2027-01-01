//! Saving the AI provider state, and knowing when a save has reached the
//! relays.

use crate::stores::ai_provider_store::{self, AiProviderState, PROVIDER_STATE_SAVE_EVENT};
use dioxus::prelude::*;

/// The AI provider state, its saves in flight, and what came of the last one.
#[derive(Clone, Copy, PartialEq)]
pub struct ProviderStateSync {
    pub state: Signal<AiProviderState>,
    /// A save is on its way to the relays.
    pub is_saving: Signal<bool>,
    /// Why the last save did not go through, when it did not.
    pub save_error: Signal<Option<String>>,
    /// Save `next_state`. It is written to the device's cache at once and
    /// published a moment later; `then` runs once that publish is known to
    /// have gone through.
    pub save: Callback<(AiProviderState, Option<Callback<()>>)>,
}

/// The state and its saves, for one page.
pub fn use_provider_state_sync() -> ProviderStateSync {
    let mut state = use_signal(AiProviderState::default);
    let mut is_saving = use_signal(|| false);
    let mut save_error = use_signal(|| None::<String>);
    // What is being published, the first event that can be its answer, the
    // session generation it belongs to, and what to do then.
    let mut pending = use_signal(|| None::<(AiProviderState, u64, u64, Option<Callback<()>>)>);
    let mut last_account_key = use_signal(crate::stores::ai_chat_store::current_account_key);

    // Immediately wipe in-memory credentials and in-flight save tracking on
    // in-place account switch or logout so a subsequent account never retains
    // or publishes the prior account's API keys.
    use_effect(move || {
        let account_key = crate::stores::ai_chat_store::current_account_key();
        if *last_account_key.peek() != account_key {
            last_account_key.set(account_key);
            state.set(AiProviderState::default());
            is_saving.set(false);
            save_error.set(None);
            pending.set(None);
        }
    });

    use_effect(move || {
        let Some((snapshot, first_answer, expected_session_gen, then)) = pending.read().clone()
        else {
            return;
        };
        if !crate::stores::auth_store::session_current(expected_session_gen) {
            pending.set(None);
            is_saving.set(false);
            return;
        }
        let Some(event) = PROVIDER_STATE_SAVE_EVENT.read().clone() else {
            return;
        };
        // An older event, or one for another save/session, is not the answer.
        if event.event_id <= first_answer
            || event.session_gen != expected_session_gen
            || event.snapshot != snapshot
        {
            return;
        }
        pending.set(None);
        is_saving.set(false);
        match event.result {
            Ok(()) => {
                save_error.set(None);
                if let Some(then) = then {
                    then.call(());
                }
            }
            Err(error) => save_error.set(Some(error)),
        }
    });

    let save = use_callback(
        move |(next_state, then): (AiProviderState, Option<Callback<()>>)| {
            let session_gen = crate::stores::auth_store::session_generation();
            let account_key = crate::stores::ai_chat_store::account_key_for_pubkey(
                crate::stores::auth_store::AUTH_STATE
                    .peek()
                    .pubkey
                    .as_deref(),
            );
            if *last_account_key.peek() != account_key {
                // Account switched before the reactive effect flushed; refuse
                // to persist a snapshot built from the outgoing account.
                last_account_key.set(account_key);
                state.set(AiProviderState::default());
                is_saving.set(false);
                save_error.set(None);
                pending.set(None);
                return;
            }
            is_saving.set(true);
            save_error.set(None);
            if let Err(error) =
                ai_provider_store::cache_provider_state_for_session(&next_state, session_gen)
            {
                save_error.set(Some(error));
                is_saving.set(false);
                return;
            }
            state.set(next_state.clone());
            let first_answer = PROVIDER_STATE_SAVE_EVENT
                .peek()
                .as_ref()
                .map(|event| event.event_id)
                .unwrap_or(0);
            pending.set(Some((next_state.clone(), first_answer, session_gen, then)));
            ai_provider_store::schedule_provider_state_save_for_session(next_state, session_gen);
        },
    );

    ProviderStateSync {
        state,
        is_saving,
        save_error,
        save,
    }
}
