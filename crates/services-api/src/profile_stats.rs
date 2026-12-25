use serde::{Deserialize, Serialize};

const NOSTR_ARCHIVES_API: &str = "https://api.nostrarchives.com";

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

pub async fn fetch_profile_stats(pubkey: &str) -> Result<ProfileStats, String> {
    if nostrblue_platform::http::is_full_proxy_active() {
        return Err(
            "Third-party profile stats API disabled while Tor/SOCKS5 proxy is active".to_string(),
        );
    }
    let url = format!(
        "{}/v1/social/{}?followers_limit=0&follows_limit=0",
        NOSTR_ARCHIVES_API, pubkey
    );
    let client = nostrblue_platform::http::http_client()
        .map_err(|e| format!("HTTP client error: {}", e))?;
    let resp = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| format!("Fetch failed: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!("API returned status: {}", resp.status()));
    }
    let response: SocialGraphResponse = resp
        .json()
        .await
        .map_err(|e| format!("Failed to deserialize: {}", e))?;
    Ok(ProfileStats {
        pubkey: pubkey.to_string(),
        followers_pubkey_count: Some(response.followers.count as u64),
    })
}
