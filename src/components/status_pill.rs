//! A status in a few words, coloured by how the thing stands: an order's,
//! a product's condition, a trade's.

use dioxus::prelude::*;

/// The colour of a status.
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PillTone {
    Neutral,
    Gray,
    Yellow,
    Orange,
    Amber,
    Green,
    Blue,
    Cyan,
    Indigo,
    Purple,
    Red,
}

impl PillTone {
    /// The Tailwind classes of the tone under a look.
    fn classes(self, look: PillLook) -> &'static str {
        match (self, look) {
            (PillTone::Neutral, _) => "bg-muted text-muted-foreground",
            (PillTone::Gray, PillLook::Pastel) => {
                "bg-gray-100 dark:bg-gray-900/30 text-gray-700 dark:text-gray-400"
            }
            (PillTone::Gray, PillLook::Tint) => "bg-gray-500/20 text-gray-600 dark:text-gray-400",
            (PillTone::Yellow, PillLook::Pastel) => {
                "bg-yellow-100 dark:bg-yellow-900/30 text-yellow-700 dark:text-yellow-400"
            }
            (PillTone::Yellow, PillLook::Tint) => {
                "bg-yellow-500/20 text-yellow-600 dark:text-yellow-400"
            }
            (PillTone::Orange, PillLook::Pastel) => {
                "bg-orange-100 dark:bg-orange-900/30 text-orange-700 dark:text-orange-400"
            }
            (PillTone::Orange, PillLook::Tint) => {
                "bg-orange-500/20 text-orange-600 dark:text-orange-400"
            }
            (PillTone::Amber, PillLook::Pastel) => {
                "bg-amber-100 dark:bg-amber-900/30 text-amber-700 dark:text-amber-400"
            }
            (PillTone::Amber, PillLook::Tint) => {
                "bg-amber-500/20 text-amber-600 dark:text-amber-400"
            }
            (PillTone::Green, PillLook::Pastel) => {
                "bg-green-100 dark:bg-green-900/30 text-green-700 dark:text-green-400"
            }
            (PillTone::Green, PillLook::Tint) => "bg-green-500/20 text-green-600 dark:text-green-400",
            (PillTone::Blue, PillLook::Pastel) => {
                "bg-blue-100 dark:bg-blue-900/30 text-blue-700 dark:text-blue-400"
            }
            (PillTone::Blue, PillLook::Tint) => "bg-blue-500/20 text-blue-600 dark:text-blue-400",
            (PillTone::Cyan, PillLook::Pastel) => {
                "bg-cyan-100 dark:bg-cyan-900/30 text-cyan-700 dark:text-cyan-400"
            }
            (PillTone::Cyan, PillLook::Tint) => "bg-cyan-500/20 text-cyan-600 dark:text-cyan-400",
            (PillTone::Indigo, PillLook::Pastel) => {
                "bg-indigo-100 dark:bg-indigo-900/30 text-indigo-700 dark:text-indigo-400"
            }
            (PillTone::Indigo, PillLook::Tint) => {
                "bg-indigo-500/20 text-indigo-600 dark:text-indigo-400"
            }
            (PillTone::Purple, PillLook::Pastel) => {
                "bg-purple-100 dark:bg-purple-900/30 text-purple-700 dark:text-purple-400"
            }
            (PillTone::Purple, PillLook::Tint) => {
                "bg-purple-500/20 text-purple-600 dark:text-purple-400"
            }
            (PillTone::Red, PillLook::Pastel) => {
                "bg-red-100 dark:bg-red-900/30 text-red-700 dark:text-red-400"
            }
            (PillTone::Red, PillLook::Tint) => "bg-red-500/20 text-red-600 dark:text-red-400",
        }
    }
}

/// How strongly the colour is laid on.
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PillLook {
    /// A pale wash with a dark word: a status on a card.
    Pastel,
    /// A light tint with the colour's own word: a status in a dense list.
    Tint,
}

/// How the ends of the pill are cut.
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PillEnds {
    Rounded,
    Round,
}

/// A status as a pill. `class` replaces the tone's colours when a pill
/// needs its own.
#[component]
pub fn StatusPill(
    tone: PillTone,
    label: String,
    #[props(default = PillLook::Pastel)]
    look: PillLook,
    #[props(default = PillEnds::Rounded)]
    ends: PillEnds,
    #[props(default)]
    class: Option<String>,
) -> Element {
    let colour = class.unwrap_or_else(|| tone.classes(look).to_string());
    rsx! {
        span {
            class: "inline-flex items-center px-2 py-0.5 text-xs font-medium {colour}",
            class: if matches!(ends, PillEnds::Rounded) { "rounded" } else { "rounded-full" },
            "{label}"
        }
    }
}
