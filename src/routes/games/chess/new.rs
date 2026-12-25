use crate::components::composer::{
    ComposerCard, ComposerField, ComposerSegmentedControl, ComposerShell, ComposerWidth,
    SegmentedOption,
};
use crate::routes::Route;
use crate::stores::chess::publish;
use crate::stores::chess::types::ChessColor;
use crate::stores::create_menu_store::CreateAction;
use dioxus::prelude::*;

#[component]
pub fn ChessGameNew() -> Element {
    let mut selected_color = use_signal(|| ChessColor::White);
    let mut opponent_input = use_signal(String::new);
    let mut is_creating = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let nav = navigator();

    let handle_submit = use_callback(move |_: ()| {
        if *is_creating.peek() {
            return;
        }
        let color = *selected_color.read();
        let opponent_str = opponent_input.read().trim().to_string();
        let opponent_pk = if opponent_str.is_empty() {
            None
        } else {
            crate::utils::nips::nip19::parse_pubkey(&opponent_str)
        };

        if !opponent_str.is_empty() && opponent_pk.is_none() {
            error.set(Some("Invalid opponent pubkey".to_string()));
            return;
        }

        is_creating.set(true);
        error.set(None);

        let nav = nav;
        spawn(async move {
            match publish::publish_challenge(color, opponent_pk).await {
                Ok(event_id) => {
                    let _ = nav.push(Route::ChessGameDetail {
                        game_id: event_id.to_hex(),
                    });
                }
                Err(e) => {
                    error.set(Some(e));
                    is_creating.set(false);
                }
            }
        });
    });

    rsx! {
        ComposerShell {
            action: Some(CreateAction::ChessGame),
            title: "New Chess Game".to_string(),
            subtitle: Some("Issue an open or direct Nostr chess challenge".to_string()),
            width: ComposerWidth::Compact,
            back_route: Some(Route::ChessHome {}),
            submit_label: "Create Game".to_string(),
            submitting_label: "Creating…".to_string(),
            can_submit: !*is_creating.read(),
            is_submitting: *is_creating.read(),
            on_submit: handle_submit,
            error: error.read().clone(),
            on_dismiss_error: move |_| error.set(None),
            has_unsaved_changes: !opponent_input.read().trim().is_empty(),

            ComposerCard {
                title: Some("Challenge Settings".to_string()),

                ComposerField { label: "Play As".to_string(),
                    ComposerSegmentedControl {
                        options: vec![
                            SegmentedOption::new("white", "♔ White"),
                            SegmentedOption::new("black", "♚ Black"),
                        ],
                        value: match *selected_color.read() {
                            ChessColor::White => "white".to_string(),
                            ChessColor::Black => "black".to_string(),
                        },
                        on_change: move |v| {
                            selected_color.set(if v == "black" {
                                ChessColor::Black
                            } else {
                                ChessColor::White
                            });
                        },
                    }
                }

                ComposerField {
                    label: "Opponent (optional)".to_string(),
                    helper: Some("Leave empty for an open challenge anyone can accept.".to_string()),
                    input {
                        r#type: "text",
                        class: "w-full px-3.5 py-2.5 rounded-xl border border-border bg-background text-foreground font-mono text-sm placeholder:text-muted-foreground/60 focus:outline-hidden focus:ring-2 focus:ring-blue-500/50",
                        placeholder: "npub or hex pubkey...",
                        value: "{opponent_input}",
                        oninput: move |e| opponent_input.set(e.value()),
                    }
                }
            }
        }
    }
}
