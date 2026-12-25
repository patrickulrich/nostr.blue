use dioxus::prelude::*;

use crate::stores::chess::types::ChessChallenge;

#[derive(Props, Clone, PartialEq)]
pub struct ChallengeCardProps {
    pub challenge: ChessChallenge,
    pub on_accept: EventHandler<()>,
}

#[component]
pub fn ChallengeCard(props: ChallengeCardProps) -> Element {
    let challenger = crate::utils::format::truncate_pubkey(&props.challenge.challenger_pubkey.to_hex());
    let color_label = match props.challenge.challenger_color {
        rschess::Color::White => "plays White",
        rschess::Color::Black => "plays Black",
    };

    rsx! {
        div { class: "rounded-xl border border-border bg-card p-3 flex items-center justify-between",
            div { class: "space-y-1",
                span { class: "text-sm text-foreground", {challenger} }
                span { class: "text-xs text-muted-foreground block", {color_label} }
            }
            button {
                class: "px-3 py-1.5 bg-primary text-primary-foreground rounded-lg text-sm hover:bg-primary/90 transition",
                onclick: move |_| props.on_accept.call(()),
                "Accept"
            }
        }
    }
}
