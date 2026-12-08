use crate::hooks::UserList;
use crate::stores::auth_store;

#[derive(Clone, PartialEq, Debug)]
pub enum FeedType {
    Following,
    FollowingWithReplies,
    Global,
    PeopleList(Box<UserList>),
    RelayFeed {
        url: String,
        name: String,
    },
    RelaySetFeed {
        name: String,
        urls: Vec<String>,
    },
}

impl FeedType {
    pub fn label(&self) -> String {
        match self {
            FeedType::Following => "Following".to_string(),
            FeedType::FollowingWithReplies => "Following + Replies".to_string(),
            FeedType::Global => "Global".to_string(),
            FeedType::PeopleList(list) => list.name.clone(),
            FeedType::RelayFeed { name, .. } => name.clone(),
            FeedType::RelaySetFeed { name, .. } => name.clone(),
        }
    }

    pub fn is_relay_feed(&self) -> bool {
        matches!(self, FeedType::RelayFeed { .. } | FeedType::RelaySetFeed { .. })
    }

    pub fn relay_urls(&self) -> Vec<String> {
        match self {
            FeedType::RelayFeed { url, .. } => vec![url.clone()],
            FeedType::RelaySetFeed { urls, .. } => urls.clone(),
            _ => Vec::new(),
        }
    }

    /// Classification rules for this feed surface — the single source of
    /// truth shared by initial load, pagination, streaming, and the
    /// real-time callbacks (`feeds::classify`).
    pub fn feed_rules(&self) -> crate::feeds::classify::FeedRules {
        use crate::feeds::classify::FeedRules;
        match self {
            FeedType::Following => FeedRules::FOLLOWING,
            FeedType::FollowingWithReplies => FeedRules::FOLLOWING_WITH_REPLIES,
            // Broadcast surfaces: kind-1 replies stay (no thread context to
            // drop them from), kind-1111 comments only as topic posts.
            FeedType::Global
            | FeedType::PeopleList(_)
            | FeedType::RelayFeed { .. }
            | FeedType::RelaySetFeed { .. } => FeedRules::BROADCAST,
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
pub enum Nip55State {
    Idle,
    Checking,
    Error(String),
}

/// Whether a feed must wait for a signer under `login_method`: there is one
/// to wait for only when the method has a signer at all.
pub fn login_method_requires_signer(login_method: Option<&auth_store::LoginMethod>) -> bool {
    login_method.is_some_and(auth_store::LoginMethod::requires_signer)
}
