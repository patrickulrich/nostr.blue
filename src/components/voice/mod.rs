//! Voice message components (NIP-A0 · kinds 1222 & 1244).
//!
//! Includes `VoiceMessageCard`, scrubbable `VoiceWaveform`, cross-platform
//! `VoiceRecorder` (with client-side WSOLA voice privacy anonymizer), and
//! `VoiceReplyComposer`.
pub mod message_card;
pub mod recorder;
pub mod reply_composer;
pub mod waveform;

pub use message_card::{VoiceMessageCard, VoiceMessageCardSkeleton};
pub use recorder::VoiceRecorder;
pub use reply_composer::VoiceReplyComposer;
