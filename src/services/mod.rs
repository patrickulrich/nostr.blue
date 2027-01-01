#[allow(unused_imports)]
pub use nostrblue_audio::services::podcasts;
#[allow(unused_imports)]
pub use podcasts::podcast_index;
#[allow(unused_imports)]
pub use podcasts::podcast_rss;

pub mod search;
pub use search::content_search;
#[allow(unused_imports)]
pub use search::engagement_fetch;
pub use search::profile_search;
#[allow(unused_imports)]
pub use search::query_parser;
pub use search::search_relays;
pub use search::trending;

pub mod payments;
#[allow(unused_imports)]
pub use payments::btc_price;
pub use payments::lnurl;
pub use payments::mempool;

#[allow(unused_imports)]
pub use nostrblue_services_api::{
    brainstorm, geocoding, openlibrary, profile_stats, social_graph, wavlake,
};
#[cfg(feature = "code_hosting")]
#[allow(unused_imports)]
pub use nostrblue_services_api::git_types;
#[cfg(feature = "scripture")]
#[allow(unused_imports)]
pub use nostrblue_services_api::{bible_api, quran_api, scripture_offline};
#[cfg(feature = "ai_chat")]
#[allow(unused_imports)]
pub use nostrblue_services_api::{mcp_client, ppq, routstr};
#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
pub use nostrblue_services_api::cloud_backup;
#[cfg(all(any(feature = "desktop", feature = "mobile_platform"), feature = "code_hosting"))]
#[allow(unused_imports)]
pub use nostrblue_services_api::git_native;

#[cfg(feature = "nests")]
pub mod nests_audio;
pub use nostrblue_core::services::admission_policy;
pub mod aggregation;
#[cfg(feature = "ai_chat")]
#[allow(unused_imports)]
pub use nostrblue_ai_chat::services::ai_chat;
#[cfg(feature = "ai_chat")]
#[allow(unused_imports)]
pub use nostrblue_ai_chat::services::ai_tools;
#[cfg(feature = "code_hosting")]
#[allow(unused_imports)]
pub use nostrblue_code::services::git_hosting;
#[cfg(all(feature = "web", feature = "code_hosting"))]
#[allow(unused_imports)]
pub use nostrblue_code::services::git_worker;
#[cfg(feature = "code_hosting")]
#[allow(unused_imports)]
pub use nostrblue_code::services::pages;
pub use nostrblue_core::services::nip05;
pub mod nsite;
pub mod push_notifications;
pub mod relay_checkup;
pub mod scheduler;
pub mod sync;
#[cfg(feature = "places")]
#[allow(unused_imports)]
pub use nostrblue_events_places::services::places;
#[cfg(feature = "places")]
#[allow(unused_imports)]
pub use nostrblue_events_places::services::places_directory;
#[cfg(feature = "places")]
#[allow(unused_imports)]
pub use nostrblue_events_places::services::btcmap_account;
#[cfg(feature = "places")]
#[allow(unused_imports)]
pub use nostrblue_events_places::services::deflock;
#[cfg(feature = "mostro")]
#[allow(unused_imports)]
pub use nostrblue_mostro_ui::services::mostro_push;
#[cfg(feature = "mostro")]
#[allow(unused_imports)]
pub use nostrblue_mostro_ui::services::mostro_deeplink;
#[allow(unused_imports)]
pub use nostrblue_audio::services::music_explore;
