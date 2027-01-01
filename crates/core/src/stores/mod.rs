pub mod account_roster;
pub mod auth_store;
pub mod bolt12_store;
pub mod bookmarks;
pub mod call_store;
#[cfg(any(
    feature = "btc",
    feature = "cashu",
    feature = "scruple",
    feature = "bch",
    feature = "spark"
))]
pub mod clink_store;
pub mod content;
pub mod edit_cache;
pub mod entity_store;
pub mod eose_tracker;
pub mod event_cache;
pub mod list_backup_guard;
pub mod map_store;
pub mod media;
pub mod memory_trim;
#[cfg(feature = "native")]
pub mod ndb;
#[allow(clippy::disallowed_methods)] // DRY wrapper: sanctioned raw SDK access lives here (see clippy.toml)
pub mod nostr_client;
#[allow(clippy::disallowed_methods)] // DRY wrapper: sanctioned raw SDK access lives here (see clippy.toml)
pub mod notification_dispatcher;
pub mod nwc_store;
pub mod onboarding_keys;
pub mod payto_targets_cache;
pub mod pow_queue;
pub mod privacy_lock;
pub mod profiles;
pub mod publish_queue;
#[allow(clippy::disallowed_methods)] // DRY wrapper: sanctioned raw SDK access lives here (see clippy.toml)
pub mod relay;
pub mod replaceable_publish;
pub mod signer;
pub mod social;
pub mod sub_assembler;
pub mod subscription_coordinator;
#[allow(clippy::disallowed_methods)] // DRY wrapper: sanctioned raw SDK access lives here (see clippy.toml)
pub mod subscription_manager;
pub mod ui;
pub mod wallet_balance_cache;

pub use content::draft_store;
pub use content::local_draft_store;
pub use content::note_draft_store;
pub use media::blossom_payment;
pub use media::blossom_store;
pub use media::blossom_uri;
pub use media::imeta;
pub use media::nip96_store;

pub use social::agent_attestation_store;
pub use social::content_policy;
pub use social::lists_store;
pub use social::pinned_notes;
pub use social::reactions_store;
pub use social::wot_store;

pub use ui::emoji_store;
pub use ui::i18n;
pub use ui::notices;
pub use ui::online_status;
pub use ui::settings_store;
pub use ui::sync_store;
pub use ui::theme_store;

/// Shared NIP-78 preference signals/consts re-exported under `stores::user_prefs`
/// inside `nostrblue-core` so core stores compile identically to root.
pub mod user_prefs {
    pub use crate::prefs_types::{
        AUTH_RESTORING, MOSTRO_PREFS_CACHE_PREFIX, Nip78LoadState, PREFS_CACHE_PREFIX,
        USER_PREFS_CREATED_AT, USER_PREFS_STATE,
    };
}
