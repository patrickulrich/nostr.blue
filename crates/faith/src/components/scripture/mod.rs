//! What the Bible and the Quran readers share: picking a translation,
//! listening, acting on a selection of verses or ayahs, searching, study panels,
//! reader typography, and social + private highlighting.

pub mod bible_context_panel;
pub mod bible_interlinear_panel;
pub mod book_chapter_picker_modal;
pub mod highlighted_snippet;
pub mod parallel_compare_modal;
pub mod passage_selection_toolbar;
pub mod reader_display_popover;
pub mod scripture_audio_menu;
pub mod scripture_highlight_modal;
pub mod scripture_search_layout;
pub mod translation_chip_group;
pub mod verse_card_modal;
pub mod verse_social_sheet;

pub use bible_context_panel::BibleContextPanel;
pub use bible_interlinear_panel::BibleInterlinearPanel;
pub use book_chapter_picker_modal::{BibleJumpModal, QuranJumpModal};
pub use highlighted_snippet::HighlightedSnippet;
pub use parallel_compare_modal::ParallelCompareModal;
pub use passage_selection_toolbar::{PassageDialogs, PassageSelectionToolbar};
pub use reader_display_popover::{reader_typography_classes, ReaderDisplayModal};
pub use scripture_audio_menu::{ReadingVoice, ScriptureAudioMenu};
pub use scripture_highlight_modal::{ScriptureHighlightDraft, ScriptureHighlightModal};
pub use scripture_search_layout::ScriptureSearchLayout;
pub use translation_chip_group::{ChipStanding, TranslationChip, TranslationChipGroup};
pub use verse_card_modal::VerseCardModal;
pub use verse_social_sheet::VerseSocialSheet;
