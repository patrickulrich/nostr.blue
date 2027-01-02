//! Shared Chat UI Kit reused across NIP-28 Public Chats (`/chats`) and
//! NIP-29 Relay-Hosted Groups (`/groups`).
//!
//! Provides:
//! - [`ChatTimeline`]: bottom-anchored chronological message stream with
//!   scroll-up history loading, floating "Jump to latest" pill, and date dividers.
//! - [`ChatMessageRow`]: compact accessible chat row with clickable `UserAvatar`,
//!   `WotAuthorCue`, `NoteFollowReportBanner`, reply context quote, `RichContent`,
//!   reaction pills, and hover/tap actions (React, Reply, Zap, Copy, Report, plus
//!   caller-supplied extra actions for Hide/Mute/Pin/Edit/Delete).
//! - [`ChatComposerBar`]: sticky bottom input with reply/edit banner, Blossom
//!   media attachment drawer, NIP-30 `EmojiPicker`, `Enter` send / `Shift+Enter`
//!   newline, and signed-out prompt.

pub mod channel_chat;
pub mod composer_bar;
pub mod message_row;
pub use nostrblue_shared_ui::components::chat_timeline as timeline;

pub use channel_chat::ChannelChat;
pub use composer_bar::ChatComposerBar;
pub use message_row::{ChatMessageRow, ChatReactionChip, ChatReplyContext};
pub use timeline::{format_chat_day_label, ChatDateDivider, ChatTimeline};
