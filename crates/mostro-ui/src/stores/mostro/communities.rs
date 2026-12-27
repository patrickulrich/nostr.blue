//! Trusted Mostro community nodes
//!
//! Static list of known Mostro daemon instances, curated from the Mostro
//! community. Used to seed the default node configuration and power the
//! community selector UI.
//!
//! Phase 6.5: the relay lists in `COMMUNITIES` are **hint-only**. The
//! authoritative relay list for the selected daemon comes from its live
//! NIP-65 (kind 10002) relay list, fetched by
//! `node_config::sync_relays_from_nip65`. The static relays here are only
//! used as a fallback during initial discovery (before the NIP-65 fetch
//! completes). Real daemons update their relay lists over time; the static
//! entries may drift from reality and should never override live data.

use super::node_config::MostroNodeConfig;

/// A single trusted Mostro community with its daemon pubkey and relays.
#[derive(Clone, Debug, PartialEq)]
pub struct MostroCommunity {
    /// Daemon hex pubkey.
    pub pubkey: &'static str,
    /// Human-readable region label.
    pub region: &'static str,
    /// Relay URLs where this daemon can be reached.
    pub relays: &'static [&'static str],
}

/// All trusted communities (synced with the official Mostro community directory).
/// The first entry is used as the default when the user has not explicitly configured a node.
pub const COMMUNITIES: &[MostroCommunity] = &[
    MostroCommunity {
        pubkey: "82fa8cb978b43c79b2156585bac2c011176a21d2aead6d9f7c575c005be88390",
        region: "Default",
        relays: &[
            "wss://mostro-p2p.tech",
            "wss://nos.lol",
            "wss://relay.mostro.network",
        ],
    },
    MostroCommunity {
        pubkey: "00000235a3e904cfe1213a8a54d6f1ec1bef7cc6bfaabd6193e82931ccf1366a",
        region: "Cuba",
        relays: &[
            "wss://relay.mostro.network",
            "wss://nos.lol",
        ],
    },
    MostroCommunity {
        pubkey: "0000cc02101ec29eea9ce623258752b9d7da66c27845ed26846dd0b0fc736b40",
        region: "España",
        relays: &[
            "wss://relay.mostro.network",
            "wss://nos.lol",
        ],
    },
    MostroCommunity {
        pubkey: "00000978acc594c506976c655b6decbf2d4af25ffdaa6680f2a9568b0a88441b",
        region: "Colombia",
        relays: &[
            "wss://relay.mostro.network",
            "wss://nos.lol",
        ],
    },
    MostroCommunity {
        pubkey: "00007cb3305fb972f5cc83f83a8fbca1e64e93c9d1369880a9fd62ef95d23f91",
        region: "Bolivia",
        relays: &[
            "wss://relay.mostro.network",
            "wss://nos.lol",
        ],
    },
    MostroCommunity {
        pubkey: "000009ee1e4b1dc7add19ab30e4ef854d7b562e208b62686fd9002b50b24dabb",
        region: "Venezuela",
        relays: &[
            "wss://relay.mostro.network",
            "wss://nos.lol",
        ],
    },
    MostroCommunity {
        pubkey: "b3626fe91b602bdbca3673bec0855221f41dc8f6d0e4027e51eaa525d68d87f2",
        region: "Argentina",
        relays: &[
            "wss://relay.mostro.network",
            "wss://nos.lol",
        ],
    },
    MostroCommunity {
        pubkey: "00037abd44e7a846689e230d5446abcd0d56a344fa81fff85c09d1929feda486",
        region: "Brasil",
        relays: &[
            "wss://relay.mostro.network",
            "wss://nos.lol",
        ],
    },
    MostroCommunity {
        pubkey: "da23a31d75572138ab8149911a04224812a34bda679caba7cb1824fdf7c592ec",
        region: "MostroEuropa",
        relays: &[
            "wss://relay.mostro.network",
            "wss://nos.lol",
        ],
    },
    MostroCommunity {
        pubkey: "001bd4747d7d265edfe3bd3b7299886146ad850d51095fe77b763c32015685b9",
        region: "Ecuador",
        relays: &[
            "wss://relay.mostro.network",
            "wss://nos.lol",
        ],
    },
    MostroCommunity {
        pubkey: "00003f6be51b51a1a0cf9c94232ab1bba1f5c1bfd5a0e8687e9647558536b791",
        region: "México",
        relays: &[
            "wss://relay.mostro.network",
            "wss://nos.lol",
        ],
    },
    MostroCommunity {
        pubkey: "5ec475cf67a53e2f4fb67731777ef99e69ee891b3a970dab2171d7a0903420b2",
        region: "Paraguay",
        relays: &[
            "wss://relay.mostro.network",
            "wss://nos.lol",
        ],
    },
];

/// Return the default node config (first community).
pub fn default_node_config() -> Option<MostroNodeConfig> {
    let c = COMMUNITIES.first()?;
    MostroNodeConfig::new(
        c.pubkey.to_string(),
        c.relays.iter().map(|s| s.to_string()).collect(),
        Some(c.region.to_string()),
    )
    .ok()
}

/// Look up a community by its daemon pubkey (case-insensitive).
pub fn find_by_pubkey(pubkey: &str) -> Option<&'static MostroCommunity> {
    let target = pubkey.trim();
    COMMUNITIES
        .iter()
        .find(|c| c.pubkey.eq_ignore_ascii_case(target))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_communities_non_empty() {
        assert!(!COMMUNITIES.is_empty());
    }

    #[test]
    fn test_default_node_config_is_valid() {
        let c = COMMUNITIES.first().unwrap();
        assert!(!c.pubkey.is_empty());
        assert!(!c.relays.is_empty());
        assert_eq!(c.pubkey.len(), 64);
    }

    #[test]
    fn test_find_by_pubkey() {
        let first = COMMUNITIES.first().unwrap();
        let found = find_by_pubkey(first.pubkey);
        assert!(found.is_some());
        assert_eq!(found.unwrap().region, first.region);
    }

    #[test]
    fn test_find_by_unknown_pubkey_returns_none() {
        assert!(find_by_pubkey("00dead").is_none());
    }
}
