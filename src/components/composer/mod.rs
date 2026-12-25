//! Shared Composer Design System (`src/components/composer/`).
//!
//! DRY chrome, form primitives, media tray (with NIP-92 `imeta` alt-text),
//! and composable Nostr publishing options shared across `/new` & `/create`
//! composer routes and inline composers.

#[allow(dead_code)]
pub mod media_tray;
pub mod nostr_options;
pub mod primitives;
pub mod shell;

#[allow(unused_imports)]
pub use media_tray::{ComposerMediaItem, ComposerMediaTray};
pub use nostr_options::{NostrOptionsCaps, NostrOptionsState, NostrPublishOptionsBar};
pub use primitives::{
    ComposerCard, ComposerField, ComposerSegmentedControl, ComposerTagChips, SegmentedOption,
};
pub use shell::{ComposerDraftBadge, ComposerShell, ComposerWidth};
