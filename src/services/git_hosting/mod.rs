//! Git Hosting Services
//!
//! Service layer for NIP-34 (Git stuff), NIP-C0 (Code Snippets), NIP-82 Releases,
//! NIP-51 Watched Repos, and draft NIP-100 Kanban boards.
#![allow(dead_code)] // NIP-34 git hosting service API surface
pub mod activity;
pub mod bounties;
pub mod conflict_detection;
pub mod discussions;
pub mod file_fetcher;
pub mod git_service;
pub use nostrblue_services_api::github_import;
pub mod issues;
pub mod kanban;
pub use nostrblue_services_api::milestones;
pub mod notifications;
pub mod pull_requests;
pub mod relay_routing;
pub mod releases;
pub mod repository;
pub mod reviews;
pub mod snippets;
pub mod ssh_keys;
pub mod stars;
pub use file_fetcher::fetch_readme;
pub use git_service::git_service;
pub use issues::*;
pub use pull_requests::*;
pub use repository::*;
pub use snippets::*;
