//! Single-leg directions over the shared proxy-aware transport.
use nostrblue_platform::http;
use nostrblue_protocol::places::Point;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RouteProfile {
    #[default]
    Driving,
    Cycling,
    Walking,
}
impl RouteProfile {
    pub fn name(self) -> &'static str {
        match self {
            Self::Driving => "driving",
            Self::Walking => "walking",
            Self::Cycling => "cycling",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "driving" => Some(Self::Driving),
            "cycling" => Some(Self::Cycling),
            "walking" => Some(Self::Walking),
            _ => None,
        }
    }
}
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Provider {
    #[default]
    Valhalla,
    Osrm,
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RouteRequest {
    pub origin: Point,
    pub destination: Point,
    pub profile: RouteProfile,
}
#[derive(Debug, Clone, PartialEq)]
pub struct RouteResult {
    pub coordinates: Vec<[f64; 2]>,
    pub km: f64,
    pub seconds: f64,
    pub provider: Provider,
    pub steps: Vec<String>,
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RouteError {
    Unavailable,
    UnsupportedProfile,
    InvalidResponse,
    Timeout,
    Unreachable,
    InvalidUrl,
}
impl RouteError {
    pub fn message(self) -> &'static str {
        match self {
            Self::Unavailable => "Routing service unavailable. Try again or open in GPS.",
            Self::UnsupportedProfile => "This routing service cannot route this travel mode.",
            Self::InvalidResponse => "The routing service returned an invalid route.",
            Self::Timeout => "The routing request timed out.",
            Self::Unreachable => "No route found. Try a different start point.",
            Self::InvalidUrl => "Check the routing server URL in Settings.",
        }
    }
}
fn decode_shape(encoded: &str) -> Option<Vec<[f64; 2]>> {
    let mut bytes = encoded.bytes().peekable();
    fn delta(bytes: &mut impl Iterator<Item = u8>) -> Option<i64> {
        let mut value = 0i64;
        for shift in (0..=30).step_by(5) {
            let b = bytes.next()?.checked_sub(63)?;
            if b > 63 {
                return None;
            }
            value |= i64::from(b & 31) << shift;
            if b < 32 {
                return Some((value >> 1) ^ -(value & 1));
            }
        }
        None
    }
    const MAX_SHAPE_POINTS: usize = 100_000;
    let (mut lat, mut lon) = (0i64, 0i64);
    let mut path = vec![];
    while bytes.peek().is_some() {
        if path.len() >= MAX_SHAPE_POINTS {
            return None;
        }
        lat = lat.checked_add(delta(&mut bytes)?)?;
        lon = lon.checked_add(delta(&mut bytes)?)?;
        path.push([lon as f64 / 1e6, lat as f64 / 1e6]);
    }
    Some(path)
}
fn parse(v: &Value, provider: Provider) -> Option<RouteResult> {
    let (coordinates, km, seconds, steps) = match provider {
        Provider::Valhalla => {
            let trip = &v["trip"];
            let leg = &trip["legs"][0];
            let steps = leg["maneuvers"]
                .as_array()?
                .iter()
                .filter_map(|s| s["instruction"].as_str().map(String::from))
                .collect();
            (
                decode_shape(leg["shape"].as_str()?)?,
                trip["summary"]["length"].as_f64()?,
                trip["summary"]["time"].as_f64()?,
                steps,
            )
        }
        Provider::Osrm => {
            let r = &v["routes"][0];
            let steps = r["legs"][0]["steps"]
                .as_array()?
                .iter()
                .filter_map(|s| {
                    let m = &s["maneuver"];
                    Some(
                        format!(
                            "{} {} {}",
                            m["type"].as_str()?,
                            m["modifier"].as_str().unwrap_or_default(),
                            s["name"].as_str().unwrap_or_default()
                        )
                        .trim()
                        .to_owned(),
                    )
                })
                .collect();
            (
                serde_json::from_value(r["geometry"]["coordinates"].clone()).ok()?,
                r["distance"].as_f64()? / 1000.,
                r["duration"].as_f64()?,
                steps,
            )
        }
    };
    if !km.is_finite()
        || !seconds.is_finite()
        || km < 0.
        || seconds < 0.
        || coordinates.len() < 2
        || coordinates
            .iter()
            .any(|[lon, lat]| Point::new(*lat, *lon).is_none())
    {
        return None;
    }
    Some(RouteResult {
        coordinates,
        km,
        seconds,
        steps,
        provider,
    })
}
async fn fetch(
    req: RouteRequest,
    provider: Provider,
    base: &str,
) -> Result<RouteResult, RouteError> {
    let client = http::http_client().map_err(|_| RouteError::Unavailable)?;
    let a = req.origin;
    let b = req.destination;
    let request = match provider {
        Provider::Valhalla => {
            let costing = match req.profile {
                RouteProfile::Driving => "auto",
                RouteProfile::Walking => "pedestrian",
                RouteProfile::Cycling => "bicycle",
            };
            let data = json!({"locations":[a,b],"costing":costing,"units":"kilometers","shape_format":"polyline6"});
            client
                .get(format!("{base}/route"))
                .query(&[("json", data.to_string())])
        }
        Provider::Osrm => client.get(format!(
            "{base}/route/v1/{}/{},{};{},{}?overview=full&geometries=geojson&steps=true",
            req.profile.name(),
            a.lon,
            a.lat,
            b.lon,
            b.lat
        )),
    };
    #[cfg(not(target_arch = "wasm32"))]
    let request = request.header(
        "User-Agent",
        concat!("nostr.blue/", env!("CARGO_PKG_VERSION")),
    );
    let resp = http::send_with_timeout(request, "Directions")
        .await
        .map_err(|s| {
            if s.contains("timed out") || s.contains("timeout") {
                RouteError::Timeout
            } else {
                RouteError::Unavailable
            }
        })?;
    if resp.status().is_server_error() || resp.status().as_u16() == 429 {
        return Err(RouteError::Unavailable);
    }
    let success = resp.status().is_success();
    let v: Value = http::read_response_json_bounded(resp, 4 * 1024 * 1024)
        .await
        .map_err(|_| RouteError::InvalidResponse)?;
    if v["code"] == "NoRoute"
        || v["code"] == "NoSegment"
        || matches!(v["error_code"].as_u64(), Some(442 | 171))
    {
        return Err(RouteError::Unreachable);
    }
    if !success {
        return Err(RouteError::InvalidResponse);
    }
    parse(&v, provider).ok_or(RouteError::InvalidResponse)
}
pub async fn route(
    req: RouteRequest,
    provider: Provider,
    custom: &str,
) -> Result<RouteResult, RouteError> {
    if !custom.trim().is_empty() {
        let url =
            http::validate_outbound_url(custom.trim(), true).map_err(|_| RouteError::InvalidUrl)?;
        if url.query().is_some() || url.fragment().is_some() {
            return Err(RouteError::InvalidUrl);
        }
        return fetch(req, provider, url.as_str().trim_end_matches('/')).await;
    }
    if provider == Provider::Valhalla {
        match fetch(req, provider, "https://valhalla1.openstreetmap.de").await {
            Err(RouteError::Unavailable | RouteError::Timeout)
                if req.profile == RouteProfile::Driving => {}
            result => return result,
        }
    }
    if req.profile != RouteProfile::Driving {
        return Err(RouteError::UnsupportedProfile);
    }
    fetch(req, Provider::Osrm, "https://router.project-osrm.org").await
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn responses() {
        let v = json!({"trip":{"legs":[{"shape":"??AC","maneuvers":[{"instruction":"Go east"}]}],"summary":{"length":2,"time":90}}});
        let r = parse(&v, Provider::Valhalla).unwrap();
        assert_eq!(r.coordinates[1], [0.000002, 0.000001]);
        assert_eq!(r.steps, ["Go east"]);
        let v = json!({"routes":[{"distance":500,"duration":90,"geometry":{"coordinates":[[2,1],[4,3]]},"legs":[{"steps":[]}]}]});
        assert_eq!(parse(&v, Provider::Osrm).unwrap().km, 0.5);
        assert!(decode_shape("~~").is_none());
        assert!(parse(&json!({}), Provider::Osrm).is_none());
    }
}
