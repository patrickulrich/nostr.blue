use nostrblue_platform::http::{http_client, read_response_json_bounded, send_with_timeout};
use serde::{Deserialize, Serialize};

const NOSTR_ARCHIVES_API: &str = "https://api.nostrarchives.com";
const MAX_SOCIAL_GRAPH_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
/// Upstream NostrArchives `POST /v1/profiles/metadata` hard-rejects batches > 500 with HTTP 400.
pub const MAX_PROFILES_METADATA_BATCH: usize = 500;
/// Upstream NostrArchives `GET /v1/social/{pubkey}` clamps limits to `<= 500`.
const MAX_SOCIAL_GRAPH_LIMIT: i64 = 500;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SocialListResponse {
    pub count: i64,
    #[serde(default)]
    pub pubkeys: Vec<String>,
}

impl SocialListResponse {
    /// Return the reported count clamped to `0` so negative upstream values
    /// never wrap into huge `u64` counts.
    pub fn count_u64(&self) -> u64 {
        u64::try_from(self.count).unwrap_or(0)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SocialGraphResponse {
    #[serde(default)]
    pub follows: SocialListResponse,
    #[serde(default)]
    pub followers: SocialListResponse,
}

fn sanitize_social_graph_response(mut response: SocialGraphResponse) -> SocialGraphResponse {
    response.follows.count = response.follows.count.max(0);
    response.followers.count = response.followers.count.max(0);
    response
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
    let encoded_pubkey = urlencoding::encode(pubkey.trim());
    let url = format!(
        "{}/v1/social/{}?follows_limit={}&follows_offset={}&followers_limit={}&followers_offset={}",
        NOSTR_ARCHIVES_API,
        encoded_pubkey,
        follows_limit.clamp(0, MAX_SOCIAL_GRAPH_LIMIT),
        follows_offset.max(0),
        followers_limit.clamp(0, MAX_SOCIAL_GRAPH_LIMIT),
        followers_offset.max(0),
    );
    let client = http_client().map_err(|e| format!("HTTP client error: {}", e))?;
    let resp = send_with_timeout(
        client.get(&url).header("Accept", "application/json"),
        "fetch social graph",
    )
    .await?;
    if !resp.status().is_success() {
        return Err(format!("API returned status: {}", resp.status()));
    }
    let response: SocialGraphResponse =
        read_response_json_bounded(resp, MAX_SOCIAL_GRAPH_RESPONSE_BYTES).await?;
    Ok(sanitize_social_graph_response(response))
}

fn chunk_profile_pubkeys(pubkeys: &[String]) -> Vec<Vec<String>> {
    pubkeys
        .chunks(MAX_PROFILES_METADATA_BATCH)
        .map(|chunk| chunk.to_vec())
        .collect()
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
    let client = http_client().map_err(|e| format!("HTTP client error: {}", e))?;
    let mut all_profiles = Vec::with_capacity(pubkeys.len());
    for batch in chunk_profile_pubkeys(&pubkeys) {
        let resp = send_with_timeout(
            client
                .post(&url)
                .header("Accept", "application/json")
                .header("Content-Type", "application/json")
                .json(&BatchMetadataRequest { pubkeys: batch }),
            "fetch profile metadata",
        )
        .await?;
        if !resp.status().is_success() {
            return Err(format!("API returned status: {}", resp.status()));
        }
        let response: BatchMetadataResponse =
            read_response_json_bounded(resp, MAX_SOCIAL_GRAPH_RESPONSE_BYTES).await?;
        all_profiles.extend(response.profiles);
    }
    Ok(all_profiles)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negative_counts_are_clamped_and_never_wrap() {
        let raw = SocialGraphResponse {
            follows: SocialListResponse {
                count: -5,
                pubkeys: vec!["abc".to_string()],
            },
            followers: SocialListResponse {
                count: i64::MIN,
                pubkeys: vec![],
            },
        };
        assert_eq!(raw.follows.count_u64(), 0);
        assert_eq!(raw.followers.count_u64(), 0);

        let sanitized = sanitize_social_graph_response(raw);
        assert_eq!(sanitized.follows.count, 0);
        assert_eq!(sanitized.followers.count, 0);
        assert_eq!(sanitized.follows.count_u64(), 0);

        let positive = SocialListResponse {
            count: 99,
            pubkeys: vec![],
        };
        assert_eq!(positive.count_u64(), 99);
    }

    #[test]
    fn profile_metadata_batches_never_exceed_upstream_500_limit() {
        let pks: Vec<String> = (0..1205).map(|i| format!("{i:064x}")).collect();
        let chunks = chunk_profile_pubkeys(&pks);
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0].len(), 500);
        assert_eq!(chunks[1].len(), 500);
        assert_eq!(chunks[2].len(), 205);
        assert!(chunks.iter().all(|c| c.len() <= MAX_PROFILES_METADATA_BATCH));
    }
}
