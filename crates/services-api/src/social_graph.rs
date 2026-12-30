use serde::{Deserialize, Serialize};

const NOSTR_ARCHIVES_API: &str = "https://api.nostrarchives.com";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SocialListResponse {
    pub count: i64,
    #[serde(default)]
    pub pubkeys: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SocialGraphResponse {
    #[serde(default)]
    pub follows: SocialListResponse,
    #[serde(default)]
    pub followers: SocialListResponse,
}

/// Unsigned, partial HTTP profile summary returned by the Nostrarchives
/// social-graph API for lightweight list display only.
///
/// SECURITY INVARIANT: These summaries carry no Nostr event signature and omit
/// payment/verification fields (`lud16`, `lud06`, `bch_address`, `clink_offer`,
/// `raw_metadata_json`, `event_created_at`). Callers MUST keep them strictly
/// local to transient display lists and NEVER insert them into global
/// `PROFILE_CACHE`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProfileMetadata {
    pub pubkey: String,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub picture: Option<String>,
    #[serde(default)]
    pub about: Option<String>,
    #[serde(default)]
    pub nip05: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BatchMetadataRequest {
    pubkeys: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BatchMetadataResponse {
    profiles: Vec<ProfileMetadata>,
}

pub async fn fetch_social_graph(
    pubkey: &str,
    follows_limit: i64,
    follows_offset: i64,
    followers_limit: i64,
    followers_offset: i64,
) -> Result<SocialGraphResponse, String> {
    if nostrblue_platform::http::is_full_proxy_active() {
        return Err(
            "Third-party social graph API disabled while Tor/SOCKS5 proxy is active".to_string(),
        );
    }
    let url = format!(
        "{}/v1/social/{}?follows_limit={}&follows_offset={}&followers_limit={}&followers_offset={}",
        NOSTR_ARCHIVES_API, pubkey, follows_limit, follows_offset, followers_limit, followers_offset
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
    Ok(response)
}

pub async fn fetch_profiles_metadata(
    pubkeys: Vec<String>,
) -> Result<Vec<ProfileMetadata>, String> {
    if nostrblue_platform::http::is_full_proxy_active() {
        return Err(
            "Third-party profile metadata API disabled while Tor/SOCKS5 proxy is active"
                .to_string(),
        );
    }
    if pubkeys.is_empty() {
        return Ok(Vec::new());
    }
    let url = format!("{}/v1/profiles/metadata", NOSTR_ARCHIVES_API);
    let client = nostrblue_platform::http::http_client()
        .map_err(|e| format!("HTTP client error: {}", e))?;
    let resp = client
        .post(&url)
        .header("Accept", "application/json")
        .header("Content-Type", "application/json")
        .json(&BatchMetadataRequest { pubkeys })
        .send()
        .await
        .map_err(|e| format!("Fetch failed: {}", e))?;
    if !resp.status().is_success() {
        return Err(format!("API returned status: {}", resp.status()));
    }
    let response: BatchMetadataResponse = resp
        .json()
        .await
        .map_err(|e| format!("Failed to deserialize: {}", e))?;
    Ok(response.profiles)
}
