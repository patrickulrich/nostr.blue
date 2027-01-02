pub use nostrblue_core::services::{
    admission_policy, brainstorm, btc_price, geocoding, interaction_counts, lnurl, mempool, nip05,
    openlibrary, profile_search, profile_stats, search, search_relays, social_graph, url_metadata,
    wavlake, yadio,
};
#[cfg(any(target_family = "wasm", feature = "mobile_platform"))]
pub use nostrblue_core::services::cloud_backup;
pub use nostrblue_services_api::git_types;
#[cfg(any(feature = "desktop", feature = "mobile_platform"))]
pub use nostrblue_services_api::git_native;

pub mod payments {
    pub use nostrblue_core::services::payments::*;
    pub mod rails {
        pub use nostrblue_core::services::payments::lightning_dispatch;
    }
}

pub mod git_hosting;
#[cfg(feature = "web")]
pub mod git_worker;
pub mod pages;
