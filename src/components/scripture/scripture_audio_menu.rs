//! A reading's audio, as a menu: the voices it can be read in, each picked
//! to play from where the reader is.

use crate::components::icons::{PlayIcon, VolumeIcon};
use dioxus::prelude::*;

/// A voice a reading can be played in: what `on_pick` receives, and what
/// the menu says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadingVoice {
    pub id: String,
    pub label: String,
}

/// The audio button, and under it the voices. With none, nothing is drawn.
#[component]
pub fn ScriptureAudioMenu(
    /// What the list of voices is called: "Audio Versions", "Audio Reciters".
    heading: String,
    voices: Vec<ReadingVoice>,
    on_pick: EventHandler<String>,
) -> Element {
    // Hooks before the early return: the voices can arrive after the first render.
    let mut is_open = use_signal(|| false);
    if voices.is_empty() {
        return VNode::empty();
    }
    rsx! {
        div { class: "relative",
            button {
                class: "p-1.5 hover:bg-muted rounded-lg transition text-muted-foreground",
                title: "Audio",
                onclick: move |evt: MouseEvent| {
                    evt.stop_propagation();
                    is_open.toggle();
                },
                VolumeIcon { class: "w-4 h-4".to_string() }
            }
            if is_open() {
                // A press anywhere else closes the menu; it is a menu, not a dialog.
                div {
                    class: "fixed inset-0 z-40",
                    onclick: move |evt: MouseEvent| {
                        evt.stop_propagation();
                        is_open.set(false);
                    },
                }
                div { class: "absolute right-0 mt-2 w-56 bg-background border border-border rounded-lg shadow-lg z-50 py-1",
                    p { class: "px-4 py-1.5 text-xs font-medium text-muted-foreground uppercase tracking-wide", "{heading}" }
                    div { class: "h-px bg-border mx-2 my-1" }
                    for voice in voices.iter() {
                        {
                            let id = voice.id.clone();
                            rsx! {
                                button {
                                    key: "{voice.id}",
                                    class: "w-full text-left px-4 py-2 hover:bg-accent transition-colors flex items-center gap-2.5",
                                    onclick: move |evt: MouseEvent| {
                                        evt.stop_propagation();
                                        is_open.set(false);
                                        on_pick.call(id.clone());
                                    },
                                    PlayIcon { class: "w-4 h-4 text-muted-foreground shrink-0".to_string() }
                                    span { class: "text-sm", "{voice.label}" }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
