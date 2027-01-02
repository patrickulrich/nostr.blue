//! The translations a scripture reader offers, as chips: those downloaded
//! for offline reading in the first row, a favorite that is not in the
//! second, the rest under them.

use dioxus::prelude::*;

/// Where a translation stands among the chips — which row it is in, and
/// how it is marked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChipStanding {
    /// Downloaded, for reading offline: the first row, with a check.
    Downloaded,
    /// A favorite that is not downloaded: the second row, with a star.
    Favorite,
    /// Neither: with the rest, plain.
    Plain,
}

/// One translation as its chip offers it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranslationChip {
    /// What identifies the translation: what `on_select` receives.
    pub id: String,
    /// What the chip says.
    pub label: String,
    /// Where it stands.
    pub standing: ChipStanding,
}

impl TranslationChip {
    fn class(&self, selected: bool) -> &'static str {
        if selected {
            "px-3 py-2 rounded-lg text-sm font-medium transition bg-primary text-primary-foreground"
        } else {
            match self.standing {
                ChipStanding::Downloaded => {
                    "px-3 py-2 rounded-lg text-sm font-medium transition bg-green-500/10 text-green-600 dark:text-green-400 hover:bg-green-500/20 border border-green-500/30"
                }
                ChipStanding::Favorite => {
                    "px-3 py-2 rounded-lg text-sm font-medium transition bg-yellow-500/10 text-yellow-600 dark:text-yellow-400 hover:bg-yellow-500/20 border border-yellow-500/30"
                }
                ChipStanding::Plain => {
                    "px-3 py-2 rounded-lg text-sm font-medium transition bg-muted/50 hover:bg-muted text-muted-foreground"
                }
            }
        }
    }
}

/// The chips for `chips`, `selected` the one chosen now and `on_select`
/// what choosing one does. `trailing` ends the last row: what the reader
/// offers besides these translations.
#[component]
pub fn TranslationChipGroup(
    chips: Vec<TranslationChip>,
    selected: String,
    on_select: EventHandler<String>,
    #[props(default)]
    trailing: Option<Element>,
) -> Element {
    let rows: [Vec<&TranslationChip>; 3] = {
        let mut rows: [Vec<&TranslationChip>; 3] = [Vec::new(), Vec::new(), Vec::new()];
        for chip in &chips {
            let row = match chip.standing {
                ChipStanding::Downloaded => 0,
                ChipStanding::Favorite => 1,
                ChipStanding::Plain => 2,
            };
            rows[row].push(chip);
        }
        rows
    };
    rsx! {
        div { class: "space-y-2",
            for row in &rows[..2] {
                if !row.is_empty() {
                    div { class: "flex flex-wrap gap-2",
                        for chip in row.iter() {
                            TranslationChipButton {
                                key: "{chip.id}",
                                chip: (*chip).clone(),
                                selected: chip.id == selected,
                                on_select,
                            }
                        }
                    }
                }
            }
            if !rows[2].is_empty() || trailing.is_some() {
                div { class: "flex flex-wrap gap-2",
                    for chip in rows[2].iter() {
                        TranslationChipButton {
                            key: "{chip.id}",
                            chip: (*chip).clone(),
                            selected: chip.id == selected,
                            on_select,
                        }
                    }
                    {trailing}
                }
            }
        }
    }
}

/// One translation, as a button that selects it.
#[component]
fn TranslationChipButton(
    chip: TranslationChip,
    selected: bool,
    on_select: EventHandler<String>,
) -> Element {
    let id = chip.id.clone();
    let (is_downloaded, is_favorite) = match chip.standing {
        ChipStanding::Downloaded => (true, false),
        ChipStanding::Favorite => (false, true),
        ChipStanding::Plain => (false, false),
    };
    rsx! {
        button {
            r#type: "button",
            class: "{chip.class(selected)} inline-flex items-center gap-1 cursor-pointer",
            onclick: move |_| on_select.call(id.clone()),
            if is_downloaded {
                crate::components::icons::CheckIcon { class: "w-3 h-3 text-emerald-500".to_string() }
            }
            if is_favorite {
                crate::components::icons::StarFilledIcon { class: "w-3 h-3 text-amber-500".to_string() }
            }
            "{chip.label}"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The chip says what was chosen; the rest of it follows its standing.
    #[test]
    fn the_class_follows_the_standing_unless_selected() {
        let chip = |standing| TranslationChip {
            id: "id".to_string(),
            label: "label".to_string(),
            standing,
        };
        let selected = chip(ChipStanding::Downloaded).class(true);
        for standing in [ChipStanding::Downloaded, ChipStanding::Favorite, ChipStanding::Plain] {
            assert_eq!(chip(standing).class(true), selected);
        }
        assert_ne!(chip(ChipStanding::Downloaded).class(false), selected);
        assert_ne!(chip(ChipStanding::Favorite).class(false), chip(ChipStanding::Plain).class(false));
    }
}
