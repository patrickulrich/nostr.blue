//! NIP-72 Communities, NIP-29 Relay Groups, NIP-28 Public Chats & Topics vertical
//! (`nostrblue-social-spaces`).

#![allow(non_snake_case)]

use std::sync::{Arc, Once};

pub use nostrblue_core::stores::relay;
pub use nostrblue_core::{error, hooks, lifecycle, map_query, platform, route_paths, services, utils};

pub mod components;
pub mod routes;
pub mod stores;

static INIT: Once = Once::new();

struct SocialSpacesGroupQueryPort;

impl lifecycle::GroupQueryPort for SocialSpacesGroupQueryPort {
    fn fetch_user_groups(
        &self,
    ) -> lifecycle::LocalBoxFuture<'static, Result<Vec<lifecycle::GroupSummary>, String>> {
        Box::pin(async {
            let groups = stores::group_store::fetch_user_groups().await?;
            Ok(groups
                .into_iter()
                .map(|g| lifecycle::GroupSummary {
                    id: g.id,
                    relay_url: g.relay_url,
                    name: g.name,
                    picture: g.picture,
                })
                .collect())
        })
    }
}

pub fn init() {
    INIT.call_once(|| {
        lifecycle::register_group_query_port(Arc::new(SocialSpacesGroupQueryPort));
    });
}
