//! Shared Composer Design System (`src/components/composer/`).
//!
//! Re-exports zero-`Route` primitives from `nostrblue-shared-ui` and provides
//! the root `Route` / `CreateAction`-typed `ComposerShell` wrapper.

#[allow(unused_imports)]
pub use nostrblue_shared_ui::components::composer::{media_tray, nostr_options, primitives};
pub mod shell;

#[allow(unused_imports)]
pub use media_tray::{ComposerMediaItem, ComposerMediaTray};
pub use nostr_options::{
    format_future_countdown, format_schedule_local_short, NostrOptionsCaps, NostrOptionsState,
    NostrPublishOptionsBar, ScheduleTarget,
};
pub use primitives::{
    ComposerCard, ComposerField, ComposerSegmentedControl, ComposerTagChips, SegmentedOption,
};
pub use shell::{ComposerDraftBadge, ComposerShell, ComposerWidth};
