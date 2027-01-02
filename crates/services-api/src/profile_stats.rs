use nostrblue_platform::http::{http_client, read_response_json_bounded, send_with_timeout};
use serde::{Deserialize, Serialize};

const NOSTR_ARCHIVES_API: &str = "https://api.nostrarchives.com";
const MAX_PROFILE_STATS_RESPONSE_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileStats {
    pub pubkey: String,
    pub followers_pubkey_count: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
struct SocialListResponse {
    count: i64,
}

#[derive(Debug, Clone, Deserialize)]
struct SocialGraphResponse {
    followers: SocialListResponse,
}

fn parse_follower_count(count: i64) -> u64 {
    u64::try_from(count).unwrap_or(0)
}

pub async fn fetch_profile_stats(pubkey: &str) -> Result<ProfileStats, String> {
    if nostrblue_platform::http::is_full_proxy_active() {
        return Err(
            "Third-party profile stats API disabled while Tor/SOCKS5 proxy is active".to_string(),
        );
    }
    let encoded_pubkey = urlencoding::encode(pubkey.trim());
    let url = format!(
        "{}/v1/social/{}?followers_limit=0&follows_limit=0",
        NOSTR_ARCHIVES_API, encoded_pubkey
    );
    let client = http_client().map_err(|e| format!("HTTP client error: {}", e))?;
    let resp = send_with_timeout(
        client.get(&url).header("Accept", "application/json"),
        "fetch profile stats",
    )
    .await?;
    if !resp.status().is_success() {
        return Err(format!("API returned status: {}", resp.status()));
    }
    let response: SocialGraphResponse =
        read_response_json_bounded(resp, MAX_PROFILE_STATS_RESPONSE_BYTES).await?;
    Ok(ProfileStats {
        pubkey: pubkey.to_string(),
        followers_pubkey_count: Some(parse_follower_count(response.followers.count)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negative_follower_counts_clamp_to_zero_without_wrapping() {
        assert_eq!(parse_follower_count(-1), 0);
        assert_eq!(parse_follower_count(i64::MIN), 0);
        assert_eq!(parse_follower_count(0), 0);
        assert_eq!(parse_follower_count(1_337), 1_337);
        assert_eq!(parse_follower_count(i64::MAX), i64::MAX as u64);
    }
}
