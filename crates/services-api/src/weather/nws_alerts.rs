use super::types::{LocationCandidate, WeatherAlert, AlertSeverity};
use nostrblue_platform::http::http_client;

/// Coarse bounding-box check covering US states and NWS-covered territories
/// (CONUS, Alaska, Hawaii, Puerto Rico/USVI, Guam/CNMI, American Samoa) so
/// non-US users never leak coordinates or burn retries against `api.weather.gov`.
fn is_in_nws_coverage(lat: f64, lon: f64) -> bool {
    if !lat.is_finite() || !lon.is_finite() {
        return false;
    }
    let conus = (24.0..=49.5).contains(&lat) && (-125.5..=-66.5).contains(&lon);
    let alaska = (51.0..=72.0).contains(&lat) && ((-180.0..=-129.0).contains(&lon) || (172.0..=180.0).contains(&lon));
    let hawaii = (18.5..=23.0).contains(&lat) && (-161.0..=-154.0).contains(&lon);
    let pr_usvi = (17.5..=19.0).contains(&lat) && (-68.0..=-64.0).contains(&lon);
    let guam_cnmi = (13.0..=21.0).contains(&lat) && (144.0..=146.5).contains(&lon);
    let am_samoa = (-15.0..=-11.0).contains(&lat) && (-172.0..=-168.0).contains(&lon);
    conus || alaska || hawaii || pr_usvi || guam_cnmi || am_samoa
}

pub async fn fetch_active_alerts(lat: f64, lon: f64) -> Result<Vec<WeatherAlert>, String> {
    if !is_in_nws_coverage(lat, lon) {
        return Ok(vec![]);
    }
    let url = format!(
        "https://api.weather.gov/alerts/active?point={},{}",
        lat, lon
    );

    let client = http_client().map_err(|e| format!("HTTP client init failed: {}", e))?;
    let response = nostrblue_platform::http::send_with_timeout(
        client
            .get(&url)
            .header("User-Agent", "(nostr.blue, https://nostr.blue)")
            .header("Accept", "application/ld+json"),
        "NWS alerts",
    )
    .await;

    let response = match response {
        Ok(r) => r,
        Err(_) => return Ok(vec![]),
    };

    if !response.status().is_success() {
        return Ok(vec![]);
    }

    let text = nostrblue_platform::http::read_response_text_bounded(response, 2 * 1024 * 1024)
        .await
        .map_err(|e| format!("Failed to read NWS response: {}", e))?;
    let body: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| format!("Failed to parse NWS response: {}", e))?;

    let features = body
        .get("@graph")
        .and_then(|g| g.as_array())
        .cloned()
        .or_else(|| {
            body.get("features")
                .and_then(|f| f.as_array())
                .cloned()
        })
        .unwrap_or_default();

    Ok(features
        .iter()
        .filter_map(|f| {
            let props = f.get("properties").or_else(|| {
                if f.get("id").is_some() || f.get("event").is_some() {
                    Some(f)
                } else {
                    None
                }
            })?;
            Some(WeatherAlert {
                id: props
                    .get("id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                event: props
                    .get("event")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Weather Alert")
                    .to_string(),
                headline: props.get("headline").and_then(|v| v.as_str()).map(String::from),
                description: props
                    .get("description")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                instruction: props
                    .get("instruction")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                severity: AlertSeverity::from_str(
                    props.get("severity").and_then(|v| v.as_str()).unwrap_or("Unknown"),
                ),
                urgency: props
                    .get("urgency")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Unknown")
                    .to_string(),
                certainty: props
                    .get("certainty")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Unknown")
                    .to_string(),
                area_desc: props
                    .get("areaDesc")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                effective: props
                    .get("effective")
                    .and_then(|v| v.as_str())
                    .map(String::from),
                expires: props.get("expires").and_then(|v| v.as_str()).map(String::from),
                sender_name: props
                    .get("senderName")
                    .and_then(|v| v.as_str())
                    .map(String::from),
            })
        })
        .collect())
}

pub async fn search_locations(query: &str) -> Result<Vec<LocationCandidate>, String> {
    let url = format!(
        "https://geocoding-api.open-meteo.com/v1/search?name={}&count=10&language=en&format=json",
        urlencoding::encode(query)
    );

    let client = http_client().map_err(|e| format!("HTTP client init failed: {}", e))?;
    let response = nostrblue_platform::http::send_with_timeout(
        client.get(&url),
        "Open-Meteo geocoding",
    )
    .await
    .map_err(|e| format!("Geocoding request failed: {}", e))?;

    if !response.status().is_success() {
        return Ok(vec![]);
    }

    #[derive(Deserialize)]
    struct GeoResponse {
        #[serde(default)]
        results: Option<Vec<GeoResult>>,
    }

    #[derive(Deserialize)]
    struct GeoResult {
        id: u64,
        name: String,
        latitude: f64,
        longitude: f64,
        #[serde(default)]
        country: Option<String>,
        #[serde(default)]
        admin1: Option<String>,
        #[serde(default)]
        timezone: Option<String>,
    }

    let text = nostrblue_platform::http::read_response_text_bounded(response, 1024 * 1024)
        .await
        .map_err(|e| format!("Failed to read geocoding: {}", e))?;
    let data: GeoResponse =
        serde_json::from_str(&text).map_err(|e| format!("Failed to parse geocoding: {}", e))?;

    Ok(data
        .results
        .unwrap_or_default()
        .into_iter()
        .map(|r| LocationCandidate {
            id: r.id,
            name: r.name,
            latitude: r.latitude,
            longitude: r.longitude,
            country: r.country,
            admin1: r.admin1,
            timezone: r.timezone,
        })
        .collect())
}

use serde::Deserialize;
