//! Raster timelines, independent of the renderer's street-level zoom.
use super::rainviewer::RainviewerMaps;
use nostrblue_platform::http;

#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub time: u64,
    pub url: String,
    pub max_zoom: u8,
    pub allow_private: bool,
}
pub fn nexrad(now: u64) -> Vec<Frame> {
    (0..=10).rev().map(|i|{
        let age=i*5;
        let suffix=if age==0{String::new()}else{format!("-m{age:02}m")};
        Frame{time:(now-now%300).saturating_sub(age*60),url:format!("https://mesonet.agron.iastate.edu/cache/tile.py/1.0.0/nexrad-n0q-900913{suffix}/{{z}}/{{x}}/{{y}}.png"),max_zoom:10,allow_private:false}
    }).collect()
}

fn same_origin(a: &url::Url, b: &url::Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

/// Validate the `host` returned in `weather-maps.json` without allowing SSRF pivots.
///
/// Returns `Ok(allow_private)` indicating whether tile URLs for this host may target
/// a private/LAN address. Private addresses are permitted **only** when the user
/// explicitly configured a non-empty custom `configured_base` AND `response_host`
/// resolves to the exact same `(scheme, host, port)` origin as `configured_base`.
pub fn validate_radar_response_host(
    configured_base: &str,
    response_host: &str,
) -> Result<bool, String> {
    let custom_base = configured_base.trim().trim_end_matches('/');
    if custom_base.is_empty() {
        http::validate_outbound_url(response_host, false)?;
        return Ok(false);
    }
    if http::validate_outbound_url(response_host, false).is_ok() {
        return Ok(false);
    }
    let base_url = http::validate_user_configured_url(custom_base, true)?;
    let resp_url = http::validate_user_configured_url(response_host, true)?;
    if same_origin(&base_url, &resp_url) {
        Ok(true)
    } else {
        Err("Radar response host redirected to a different private origin".into())
    }
}

fn validate_radar_url(raw: &str, allow_private: bool) -> Result<url::Url, String> {
    if allow_private {
        http::validate_user_configured_url(raw, true)
    } else {
        http::validate_outbound_url(raw, false)
    }
}

fn build_radar_frame_url(
    host: &str,
    frame_path: &str,
    allow_private: bool,
) -> Result<String, String> {
    let base_url = validate_radar_url(host, allow_private)?;
    if !frame_path.starts_with('/')
        || frame_path.starts_with("//")
        || frame_path.contains("..")
        || !frame_path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.'))
    {
        return Err("Invalid radar frame path".into());
    }
    let clean_host = host.trim().trim_end_matches('/');
    let probe = format!("{clean_host}{frame_path}/256/0/0/0/2/1_1.png");
    let resolved = validate_radar_url(&probe, allow_private)?;
    if !same_origin(&resolved, &base_url) {
        return Err("Radar frame path redirected off configured host".into());
    }
    Ok(format!("{clean_host}{frame_path}/256/{{z}}/{{x}}/{{y}}/2/1_1.png"))
}

pub async fn global(base: &str) -> Result<Vec<Frame>, String> {
    let configured_base = base.trim().trim_end_matches('/');
    let base_effective = if configured_base.is_empty() {
        "https://api.rainviewer.com"
    } else {
        configured_base
    };
    let url = validate_radar_url(
        &format!("{base_effective}/public/weather-maps.json"),
        !configured_base.is_empty(),
    )?;
    let request = http::http_client()
        .map_err(|_| "Radar client unavailable")?
        .get(url);
    let resp = http::send_with_timeout(request, "Radar")
        .await
        .map_err(|_| "Radar unavailable")?;
    if !resp.status().is_success() {
        return Err("Radar unavailable".into());
    }
    let data: RainviewerMaps = http::read_response_json_bounded(resp, 512 * 1024)
        .await
        .map_err(|_| "Invalid radar response")?;
    if data.radar.past.is_empty() {
        return Err("No recent radar images".into());
    }
    let allow_private = validate_radar_response_host(configured_base, &data.host)?;
    let frames: Vec<Frame> = data
        .radar
        .past
        .into_iter()
        .filter_map(|frame| {
            let url = build_radar_frame_url(&data.host, &frame.path, allow_private).ok()?;
            Some(Frame {
                time: frame.time,
                max_zoom: 7,
                url,
                allow_private,
            })
        })
        .collect();
    if frames.is_empty() {
        return Err("No valid radar images".into());
    }
    Ok(frames)
}
#[cfg(test)]
mod tests {
    #[test]
    fn timeline_is_ordered_and_padded() {
        let t = super::nexrad(6005);
        assert_eq!(t.len(), 11);
        assert!(t[0].url.contains("-m50m/"));
        assert!(t[9].url.contains("-m05m/"));
        assert!(t[10].url.ends_with("900913/{z}/{x}/{y}.png"));
        assert_eq!(t[10].time - t[0].time, 3000);
        assert!(t.iter().all(|f| !f.allow_private));
    }

    #[test]
    fn rejects_domain_suffix_and_traversal_frame_paths() {
        let host = "https://tilecache.rainviewer.com";
        assert!(super::build_radar_frame_url(host, "/v2/radar/1700000000", false).is_ok());
        assert!(super::build_radar_frame_url(host, ".attacker.example/x", false).is_err());
        assert!(super::build_radar_frame_url(host, "@attacker.example/x", false).is_err());
        assert!(super::build_radar_frame_url(host, "//attacker.example/x", false).is_err());
        assert!(super::build_radar_frame_url(host, "/v2/../etc/passwd", false).is_err());
        assert!(super::build_radar_frame_url(host, "/v2/radar?foo=bar", false).is_err());
    }

    #[test]
    fn allows_same_origin_private_librewxr_and_blocks_ssrf_pivots() {
        // User-configured LAN LibreWXR serving tiles from the same origin: allowed.
        let allow = super::validate_radar_response_host(
            "http://192.168.1.50:8080/",
            "http://192.168.1.50:8080",
        )
        .expect("same-origin LAN LibreWXR should be accepted");
        assert!(allow);
        assert!(
            super::build_radar_frame_url("http://192.168.1.50:8080", "/v2/radar/1700000000", allow)
                .is_ok()
        );

        // Configured LAN server trying to pivot to a different private IP or port: rejected.
        assert!(super::validate_radar_response_host(
            "http://192.168.1.50:8080",
            "http://127.0.0.1:8080"
        )
        .is_err());
        assert!(super::validate_radar_response_host(
            "http://192.168.1.50:8080",
            "http://192.168.1.50:9090"
        )
        .is_err());

        // Default RainViewer (empty custom base) returning any private IP: rejected.
        assert!(super::validate_radar_response_host("", "http://192.168.1.50:8080").is_err());
        assert!(super::validate_radar_response_host("", "http://127.0.0.1:8080").is_err());

        // Cloud metadata & unspecified addresses are ALWAYS rejected even if configured.
        assert!(super::validate_radar_response_host(
            "http://169.254.169.254",
            "http://169.254.169.254"
        )
        .is_err());
        assert!(super::validate_radar_response_host(
            "http://0.0.0.0:8080",
            "http://0.0.0.0:8080"
        )
        .is_err());

        // Plaintext HTTP on a public clearnet host is still rejected.
        assert!(super::validate_radar_response_host(
            "http://radar.example.com",
            "http://radar.example.com"
        )
        .is_err());

        // Public RainViewer host: accepted with allow_private = false.
        assert_eq!(
            super::validate_radar_response_host("", "https://tilecache.rainviewer.com"),
            Ok(false)
        );
    }
}
