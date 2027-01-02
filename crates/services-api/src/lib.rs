//! Stateless external API clients, weather, scripture, RSS, cloud backup crypto,
//! and pure search/git services for nostr.blue (depends only on
//! `nostrblue-protocol` and `nostrblue-platform`).

pub mod bible_api;
pub(crate) mod bible_datasets;
pub mod brainstorm;
pub mod cloud_backup;
pub mod geocoding;
#[cfg(all(any(feature = "desktop", feature = "mobile_platform"), feature = "code_hosting"))]
pub mod git_native;
pub mod git_types;
pub mod github_import;
pub(crate) mod http_json;
pub mod mcp_client;
pub mod mempool;
pub mod milestones;
pub mod openlibrary;
pub mod pmtiles_extract;
pub mod podcast_rss;
pub mod ppq;
pub mod profile_stats;
pub mod query_parser;
pub mod quran_api;
pub mod routstr;
pub mod scruple_electrum;
pub mod scripture_offline;
pub mod scripture_ref;
pub mod social_graph;
pub mod url_metadata;
pub mod wavlake;
pub mod weather;
pub mod routing;

#[cfg(feature = "places")]
pub mod btcmap;
