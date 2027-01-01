//! Shared event interaction counts DTO (`InteractionCounts`) used across
//! feeds, cards, viewers, and vertical crates (`crates/knowledge-base`, etc.).

/// Aggregated interaction counts for a single event.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct InteractionCounts {
    pub replies: usize,
    pub likes: usize,
    pub reposts: usize,
    pub zaps: usize,
    pub zap_amount_sats: u64,
    /// Verified NIP-B1 (`kind:9736`) BOLT12 zap breakdown in satoshis (subset of `zap_amount_sats`)
    pub bolt12_zap_sats: u64,
    /// Confirmed NIP-BC (`kind:8333`) on-chain BTC zap breakdown in satoshis (subset of `zap_amount_sats`)
    pub onchain_zap_sats: u64,
    /// Verified Scruple (`kind:9322`) tip count for this event
    pub scruple_tips: usize,
    /// Verified Scruple (`kind:9322`) tip total in exact grains
    pub scruple_tip_grains: u64,
    /// Verified Bitcoin Cash (`kind:9323` + legacy `kind:9735` `#bch-tip`) tip count for this event
    pub bch_tips: usize,
    /// Verified Bitcoin Cash tip total in exact on-chain satoshis
    pub bch_tip_sats: u64,
    /// Whether the current user has liked this event (None if not checked)
    pub user_liked: Option<bool>,
    /// The current user's reaction emoji if they reacted (None if not checked or no reaction)
    pub user_reaction: Option<String>,
    /// The URL for custom emoji reactions (NIP-30) - only set if user_reaction is a custom emoji
    pub user_reaction_url: Option<String>,
    /// Whether the current user has reposted this event (None if not checked)
    pub user_reposted: Option<bool>,
    /// The event ID of the current user's repost (for undo)
    pub user_repost_id: Option<String>,
    /// Whether the current user has zapped this event (None if not checked)
    pub user_zapped: Option<bool>,
    /// Whether the current user has sent a Scruple tip to this event (None if not checked)
    pub user_scruple_tipped: Option<bool>,
    /// Whether the current user has sent a verified BCH tip to this event (None if not checked)
    pub user_bch_tipped: Option<bool>,
}

impl InteractionCounts {
    /// Merge another (fresher or partial) observation into this one.
    pub fn merge_max(&mut self, other: &Self) {
        self.replies = self.replies.max(other.replies);
        self.likes = self.likes.max(other.likes);
        self.reposts = self.reposts.max(other.reposts);
        self.zaps = self.zaps.max(other.zaps);
        self.zap_amount_sats = self.zap_amount_sats.max(other.zap_amount_sats);
        self.bolt12_zap_sats = self.bolt12_zap_sats.max(other.bolt12_zap_sats);
        self.onchain_zap_sats = self.onchain_zap_sats.max(other.onchain_zap_sats);
        self.scruple_tips = self.scruple_tips.max(other.scruple_tips);
        self.scruple_tip_grains = self.scruple_tip_grains.max(other.scruple_tip_grains);
        self.bch_tips = self.bch_tips.max(other.bch_tips);
        self.bch_tip_sats = self.bch_tip_sats.max(other.bch_tip_sats);
        if other.user_liked.is_some() {
            self.user_liked = other.user_liked;
        }
        if other.user_reaction.is_some() {
            self.user_reaction = other.user_reaction.clone();
        }
        if other.user_reaction_url.is_some() {
            self.user_reaction_url = other.user_reaction_url.clone();
        }
        if other.user_reposted.is_some() {
            self.user_reposted = other.user_reposted;
        }
        if other.user_repost_id.is_some() {
            self.user_repost_id = other.user_repost_id.clone();
        }
        if other.user_zapped.is_some() {
            self.user_zapped = other.user_zapped;
        }
        if other.user_scruple_tipped.is_some() {
            self.user_scruple_tipped = other.user_scruple_tipped;
        }
        if other.user_bch_tipped.is_some() {
            self.user_bch_tipped = other.user_bch_tipped;
        }
    }

    /// Add another observation's counters into this one.
    pub fn add_counters(&mut self, other: &Self) {
        self.replies += other.replies;
        self.likes += other.likes;
        self.reposts += other.reposts;
        self.zaps += other.zaps;
        self.zap_amount_sats = self.zap_amount_sats.saturating_add(other.zap_amount_sats);
        self.bolt12_zap_sats = self.bolt12_zap_sats.saturating_add(other.bolt12_zap_sats);
        self.onchain_zap_sats = self.onchain_zap_sats.saturating_add(other.onchain_zap_sats);
        self.scruple_tips += other.scruple_tips;
        self.scruple_tip_grains = self
            .scruple_tip_grains
            .saturating_add(other.scruple_tip_grains);
        self.bch_tips += other.bch_tips;
        self.bch_tip_sats = self.bch_tip_sats.saturating_add(other.bch_tip_sats);
    }
}
