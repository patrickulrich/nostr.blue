//! What the Bible and the Quran readers share: picking a translation,
//! listening, acting on a selection of verses or ayahs, and searching.

pub mod highlighted_snippet;
pub mod passage_selection_toolbar;
pub mod scripture_audio_menu;
pub mod scripture_search_layout;
pub mod translation_chip_group;

pub use highlighted_snippet::HighlightedSnippet;
pub use passage_selection_toolbar::{PassageDialogs, PassageSelectionToolbar};
pub use scripture_audio_menu::{ReadingVoice, ScriptureAudioMenu};
pub use scripture_search_layout::ScriptureSearchLayout;
pub use translation_chip_group::{ChipStanding, TranslationChip, TranslationChipGroup};
