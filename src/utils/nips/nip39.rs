//! NIP-39: External Identities in Profiles
//!
//! Handles parsing and publishing of kind 10011 events with `i` tags
//! that link Nostr profiles to external identities (GitHub, Twitter,
//! Mastodon, Telegram, Bluesky, Discord, and arbitrary custom platforms).
//!
//! Tag format: `["i", "platform:identity", "proof", ...optional_extra]`
use crate::stores::{nostr_client, relay};
use nostr_sdk::prelude::*;
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub const KIND_EXTERNAL_IDENTITIES: u16 = 10011;

/// Canonical NIP-39 verification statement for external identity proofs.
pub fn verification_text(npub: &str) -> String {
    format!("Verifying that I control the following Nostr public key: {npub}")
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ExternalIdentityInfo {
    pub platform: String,
    pub ident: String,
    pub proof: String,
    /// Trailing `"i"` tag elements beyond `[platform:ident, proof]`, preserved
    /// verbatim per NIP-39 (`i` tags with > 2 values SHOULD be processed).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_values: Vec<String>,
}

impl ExternalIdentityInfo {
    pub fn new(platform: impl Into<String>, ident: impl Into<String>, proof: impl Into<String>) -> Self {
        Self {
            platform: platform.into(),
            ident: ident.into(),
            proof: proof.into(),
            extra_values: Vec::new(),
        }
    }

    pub fn proof_url(&self) -> String {
        match self.platform.as_str() {
            "github" => format!("https://gist.github.com/{}/{}", self.ident, self.proof),
            "twitter" => format!("https://x.com/{}/status/{}", self.ident, self.proof),
            "mastodon" => format!("https://{}/{}", self.ident, self.proof),
            "telegram" => format!("https://t.me/{}", self.proof),
            "bluesky" => format!("https://bsky.app/profile/{}/post/{}", self.ident, self.proof),
            "discord" => format!("https://discord.com/channels/{}", self.proof),
            _ => String::new(),
        }
    }

    pub fn display_name(&self) -> String {
        if self.platform == "mastodon"
            && let Some(pos) = self.ident.find("/@")
        {
            let domain = &self.ident[..pos];
            let username = &self.ident[pos + 2..];
            return format!("{}@{}", username, domain);
        }
        self.ident.clone()
    }

    /// Convert to a raw Nostr `"i"` tag preserving custom platforms and any
    /// trailing tag elements beyond `[platform:ident, proof]`.
    pub fn to_tag(&self) -> Tag {
        let mut values = Vec::with_capacity(2 + self.extra_values.len());
        values.push(format!("{}:{}", self.platform, self.ident));
        values.push(self.proof.clone());
        values.extend(self.extra_values.iter().cloned());
        Tag::custom("i", values)
    }
}

impl From<&Identity> for ExternalIdentityInfo {
    fn from(identity: &Identity) -> Self {
        Self::new(
            identity.platform.to_string(),
            identity.ident.clone(),
            identity.proof.clone(),
        )
    }
}

/// Parse raw `"i"` tags directly from an event (`kind:10011` or legacy `kind:0`),
/// preserving `bluesky`, `discord`, custom platforms, and trailing elements (`> 2` values).
pub fn parse_identities(event: &Event) -> Vec<ExternalIdentityInfo> {
    event
        .tags
        .iter()
        .filter_map(|tag| {
            let slice = tag.as_slice();
            if slice.first().map(String::as_str) != Some("i") || slice.len() < 3 {
                return None;
            }
            let platform_ident = slice[1].trim();
            let proof = slice[2].trim();
            let (raw_platform, raw_ident) = platform_ident.split_once(':')?;
            let platform = raw_platform.trim().to_ascii_lowercase();
            let ident = raw_ident.trim();
            if platform.is_empty() || ident.is_empty() || proof.is_empty() {
                return None;
            }
            let extra_values: Vec<String> = slice[3..].to_vec();
            Some(ExternalIdentityInfo {
                platform,
                ident: ident.to_string(),
                proof: proof.to_string(),
                extra_values,
            })
        })
        .collect()
}

pub async fn fetch_external_identities(pubkey: &str) -> Result<Vec<ExternalIdentityInfo>, String> {
    let pk = crate::utils::nips::nip19::parse_pubkey(pubkey)
        .ok_or_else(|| format!("Invalid pubkey: {pubkey}"))?;

    let filter = Filter::new()
        .kind(Kind::Custom(KIND_EXTERNAL_IDENTITIES))
        .author(pk)
        .limit(1);

    let events = nostr_client::fetch_events_aggregated(filter, Duration::from_secs(10))
        .await
        .map_err(|e| format!("Failed to fetch external identities: {}", e))?;

    if let Some(event) = events.into_iter().max_by_key(|e| e.created_at.as_secs()) {
        let identities = parse_identities(&event);
        if !identities.is_empty() {
            return Ok(identities);
        }
    }

    // Read-only fallback to legacy `kind:0` `"i"` tags when `kind:10011` is absent.
    if let Some(client) = nostr_client::get_client() {
        let meta_filter = Filter::new().kind(Kind::Metadata).author(pk).limit(1);
        let mut meta_events: Vec<Event> = client
            .database()
            .query(meta_filter.clone())
            .await
            .map(|evs| evs.into_iter().collect())
            .unwrap_or_default();
        if meta_events.is_empty()
            && let Ok(indexed) =
                relay::nip65::fetch_events_from_indexers(&client, meta_filter, Duration::from_secs(5))
                    .await
        {
            meta_events = indexed;
        }
        if let Some(kind0) = meta_events
            .into_iter()
            .max_by_key(|e| e.created_at.as_secs())
        {
            let legacy_identities = parse_identities(&kind0);
            if !legacy_identities.is_empty() {
                return Ok(legacy_identities);
            }
        }
    }

    Ok(Vec::new())
}

fn strip_query_and_fragment(s: &str) -> &str {
    s.split(['?', '#']).next().unwrap_or(s)
}

pub fn parse_github_proof_url(url: &str) -> Option<ExternalIdentityInfo> {
    let url = url.trim();
    let path = url
        .strip_prefix("https://gist.github.com/")
        .or_else(|| url.strip_prefix("http://gist.github.com/"))?;
    let path = strip_query_and_fragment(path);
    let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() >= 2 {
        let username = parts[0].trim_end_matches('/');
        let gist_id = parts[1].trim_end_matches('/');
        if !username.is_empty() && !gist_id.is_empty() {
            return Some(ExternalIdentityInfo::new(
                "github",
                username.to_ascii_lowercase(),
                gist_id,
            ));
        }
    }
    None
}

pub fn parse_twitter_proof_url(url: &str) -> Option<ExternalIdentityInfo> {
    let url = url.trim();
    let path = url
        .strip_prefix("https://x.com/")
        .or_else(|| url.strip_prefix("https://twitter.com/"))
        .or_else(|| url.strip_prefix("http://x.com/"))
        .or_else(|| url.strip_prefix("http://twitter.com/"))?;
    let path = strip_query_and_fragment(path);
    let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() >= 3 && parts[1] == "status" {
        let username = parts[0].trim_end_matches('/');
        let status_id = parts[2].trim_end_matches('/');
        if !username.is_empty() && !status_id.is_empty() {
            return Some(ExternalIdentityInfo::new(
                "twitter",
                username.to_ascii_lowercase(),
                status_id,
            ));
        }
    }
    None
}

pub fn parse_mastodon_proof_url(url: &str) -> Option<ExternalIdentityInfo> {
    let url = url.trim();
    let path = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let path = strip_query_and_fragment(path);
    let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() >= 3 {
        let server = parts[0].to_ascii_lowercase();
        let user_part = parts[1];
        let post_id = parts[2].trim_end_matches('/');
        if !server.is_empty() && !post_id.is_empty() {
            let username = user_part
                .strip_prefix('@')
                .unwrap_or(user_part)
                .to_ascii_lowercase();
            if !username.is_empty() {
                let ident = format!("{server}/@{username}");
                return Some(ExternalIdentityInfo::new("mastodon", ident, post_id));
            }
        }
    }
    None
}

pub fn parse_telegram_proof_url(
    url: &str,
    existing_ident: Option<&str>,
) -> Option<ExternalIdentityInfo> {
    let url = url.trim();
    let path = url
        .strip_prefix("https://t.me/")
        .or_else(|| url.strip_prefix("http://t.me/"))
        .or_else(|| url.strip_prefix("https://telegram.me/"))?;
    let path = strip_query_and_fragment(path).trim_matches('/');
    let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() >= 2 {
        let proof = format!("{}/{}", parts[0], parts[1]);
        let ident = existing_ident
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(parts[0]);
        return Some(ExternalIdentityInfo::new("telegram", ident, proof));
    }
    None
}

pub fn parse_bluesky_proof_url(url: &str) -> Option<ExternalIdentityInfo> {
    let url = url.trim();
    let path = url
        .strip_prefix("https://bsky.app/profile/")
        .or_else(|| url.strip_prefix("http://bsky.app/profile/"))?;
    let path = strip_query_and_fragment(path);
    let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() >= 3 && parts[1] == "post" {
        let identity = parts[0].trim();
        let post_id = parts[2].trim();
        if !identity.is_empty() && !post_id.is_empty() {
            let normalized_ident = if identity.starts_with("did:") {
                identity.to_string()
            } else {
                identity.to_ascii_lowercase()
            };
            return Some(ExternalIdentityInfo::new(
                "bluesky",
                normalized_ident,
                post_id,
            ));
        }
    }
    None
}

pub fn parse_discord_proof_url(
    url: &str,
    existing_ident: Option<&str>,
) -> Option<ExternalIdentityInfo> {
    let url = url.trim();
    let path = url
        .strip_prefix("https://discord.com/channels/")
        .or_else(|| url.strip_prefix("https://ptb.discord.com/channels/"))
        .or_else(|| url.strip_prefix("https://canary.discord.com/channels/"))
        .or_else(|| url.strip_prefix("https://discordapp.com/channels/"))?;
    let path = strip_query_and_fragment(path).trim_matches('/');
    let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() >= 3 && parts[0..3].iter().all(|p| p.chars().all(|c| c.is_ascii_digit())) {
        let proof = format!("{}/{}/{}", parts[0], parts[1], parts[2]);
        let ident = existing_ident
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(parts[0]);
        return Some(ExternalIdentityInfo::new("discord", ident, proof));
    }
    None
}

pub async fn publish_external_identities(
    identities: Vec<ExternalIdentityInfo>,
) -> Result<String, String> {
    let _client = nostr_client::get_client().ok_or("Client not initialized")?;
    if !nostr_client::has_signer() {
        return Err("No signer available".to_string());
    }

    let tags: Vec<Tag> = identities.into_iter().map(|id| id.to_tag()).collect();

    let builder = EventBuilder::new(Kind::Custom(KIND_EXTERNAL_IDENTITIES), "").tags(tags);

    let event = crate::stores::publish_queue::enqueue_builder(
        builder,
        crate::stores::publish_queue::types::QueueEventType::Other(
            "external_identity".to_string(),
        ),
    )
    .await
    .map_err(|e| format!("Failed to sign external identities: {}", e))?;

    let event_id = event.id.to_hex();

    Ok(event_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nostr::event::FinalizeEvent;
    use nostr::key::Keys;

    #[test]
    fn test_parse_github_proof_url() {
        let id = parse_github_proof_url(
            "https://gist.github.com/SemiSol/9721ce4ee4fceb91c9711ca2a6c9a5ab",
        )
        .unwrap();
        assert_eq!(id.platform, "github");
        assert_eq!(id.ident, "semisol");
        assert_eq!(id.proof, "9721ce4ee4fceb91c9711ca2a6c9a5ab");
    }

    #[test]
    fn test_parse_twitter_proof_url() {
        let id = parse_twitter_proof_url(
            "https://x.com/semisol_public/status/1619358434134196225",
        )
        .unwrap();
        assert_eq!(id.platform, "twitter");
        assert_eq!(id.ident, "semisol_public");
        assert_eq!(id.proof, "1619358434134196225");
    }

    #[test]
    fn test_parse_twitter_proof_url_legacy() {
        let id = parse_twitter_proof_url(
            "https://twitter.com/semisol_public/status/1619358434134196225",
        )
        .unwrap();
        assert_eq!(id.platform, "twitter");
        assert_eq!(id.ident, "semisol_public");
    }

    #[test]
    fn test_parse_mastodon_proof_url_lowercases_server_and_username() {
        let id = parse_mastodon_proof_url(
            "https://BitcoinHackers.ORG/@SemiSol/109775066355589974",
        )
        .unwrap();
        assert_eq!(id.platform, "mastodon");
        assert_eq!(id.ident, "bitcoinhackers.org/@semisol");
        assert_eq!(id.proof, "109775066355589974");
    }

    #[test]
    fn test_parse_and_build_bluesky_and_discord_proof_urls() {
        let bsky = parse_bluesky_proof_url(
            "https://bsky.app/profile/Alice.Bsky.Social/post/3k7abc123?utm=1",
        )
        .unwrap();
        assert_eq!(bsky.platform, "bluesky");
        assert_eq!(bsky.ident, "alice.bsky.social");
        assert_eq!(bsky.proof, "3k7abc123");
        assert_eq!(
            bsky.proof_url(),
            "https://bsky.app/profile/alice.bsky.social/post/3k7abc123"
        );

        let discord = parse_discord_proof_url(
            "https://discord.com/channels/111111111/222222222/333333333",
            Some("alice#0001"),
        )
        .unwrap();
        assert_eq!(discord.platform, "discord");
        assert_eq!(discord.ident, "alice#0001");
        assert_eq!(discord.proof, "111111111/222222222/333333333");
        assert_eq!(
            discord.proof_url(),
            "https://discord.com/channels/111111111/222222222/333333333"
        );
    }

    #[test]
    fn test_parse_identities_preserves_bluesky_discord_custom_and_extra_elements() {
        let keys = Keys::generate();
        let ev = EventBuilder::new(Kind::Custom(KIND_EXTERNAL_IDENTITIES), "")
            .tags(vec![
                Tag::custom("i", vec!["bluesky:alice.bsky.social", "3k7xyz"]),
                Tag::custom("i", vec!["discord:alice", "11/22/33"]),
                Tag::custom("i", vec!["keybase:alice", "proof123", "extra-hint", "v2"]),
                Tag::custom("i", vec!["telegram:1087295469", "nostrdirectory/770"]),
                // Malformed i-tags must be skipped
                Tag::custom("i", vec!["nocolon", "proof"]),
                Tag::custom("i", vec!["github:user"]),
            ])
            .finalize(&keys)
            .unwrap();

        let parsed = parse_identities(&ev);
        assert_eq!(parsed.len(), 4);
        assert_eq!(parsed[0].platform, "bluesky");
        assert_eq!(parsed[1].platform, "discord");
        assert_eq!(parsed[2].platform, "keybase");
        assert_eq!(parsed[2].ident, "alice");
        assert_eq!(parsed[2].proof, "proof123");
        assert_eq!(
            parsed[2].extra_values,
            vec!["extra-hint".to_string(), "v2".to_string()]
        );
        // Round-trip `to_tag()` preserves all trailing elements verbatim.
        assert_eq!(
            parsed[2].to_tag().as_slice(),
            &["i", "keybase:alice", "proof123", "extra-hint", "v2"]
        );
        assert_eq!(parsed[3].platform, "telegram");
    }

    #[test]
    fn test_verification_text_matches_nip39() {
        assert_eq!(
            verification_text("npub1example"),
            "Verifying that I control the following Nostr public key: npub1example"
        );
    }

    #[test]
    fn test_proof_url_github() {
        let info = ExternalIdentityInfo::new(
            "github",
            "semisol",
            "9721ce4ee4fceb91c9711ca2a6c9a5ab",
        );
        assert_eq!(
            info.proof_url(),
            "https://gist.github.com/semisol/9721ce4ee4fceb91c9711ca2a6c9a5ab"
        );
    }

    #[test]
    fn test_proof_url_twitter() {
        let info = ExternalIdentityInfo::new("twitter", "semisol_public", "1619358434134196225");
        assert_eq!(
            info.proof_url(),
            "https://x.com/semisol_public/status/1619358434134196225"
        );
    }

    #[test]
    fn test_proof_url_mastodon() {
        let info = ExternalIdentityInfo::new(
            "mastodon",
            "bitcoinhackers.org/@semisol",
            "109775066355589974",
        );
        assert_eq!(
            info.proof_url(),
            "https://bitcoinhackers.org/@semisol/109775066355589974"
        );
    }

    #[test]
    fn test_proof_url_telegram() {
        let info = ExternalIdentityInfo::new("telegram", "1087295469", "nostrdirectory/770");
        assert_eq!(info.proof_url(), "https://t.me/nostrdirectory/770");
    }

    #[test]
    fn test_display_name_mastodon() {
        let info = ExternalIdentityInfo::new(
            "mastodon",
            "bitcoinhackers.org/@semisol",
            "109775066355589974",
        );
        assert_eq!(info.display_name(), "semisol@bitcoinhackers.org");
    }

    #[test]
    fn test_display_name_github() {
        let info = ExternalIdentityInfo::new("github", "semisol", "abc");
        assert_eq!(info.display_name(), "semisol");
    }

    #[test]
    fn test_parse_invalid_urls() {
        assert!(parse_github_proof_url("not a url").is_none());
        assert!(parse_twitter_proof_url("https://x.com/").is_none());
        assert!(parse_mastodon_proof_url("not a url").is_none());
        assert!(parse_bluesky_proof_url("https://bsky.app/profile/alice").is_none());
        assert!(parse_discord_proof_url("https://discord.com/channels/abc/def/ghi", None).is_none());
        assert!(parse_telegram_proof_url("https://t.me/onlyone", None).is_none());
    }
}
