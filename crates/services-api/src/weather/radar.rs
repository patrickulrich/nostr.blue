//! Raster timelines, independent of the renderer's street-level zoom.
use super::rainviewer::RainviewerMaps;
use nostrblue_platform::http;

#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub time: u64,
    pub url: String,
    pub max_zoom: u8,
}
pub fn nexrad(now: u64) -> Vec<Frame> {
    (0..=10).rev().map(|i|{
        let age=i*5;
        let suffix=if age==0{String::new()}else{format!("-m{age:02}m")};
        Frame{time:(now-now%300).saturating_sub(age*60),url:format!("https://mesonet.agron.iastate.edu/cache/tile.py/1.0.0/nexrad-n0q-900913{suffix}/{{z}}/{{x}}/{{y}}.png"),max_zoom:10}
    }).collect()
}
pub async fn global(base: &str) -> Result<Vec<Frame>, String> {
    let base = if base.trim().is_empty() {
        "https://api.rainviewer.com"
    } else {
        base.trim().trim_end_matches('/')
    };
    let url = http::validate_outbound_url(&format!("{base}/public/weather-maps.json"), true)?;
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
    http::validate_outbound_url(&data.host, false)?;
    Ok(data
        .radar
        .past
        .into_iter()
        .map(|frame| Frame {
            time: frame.time,
            max_zoom: 7,
            url: format!(
                "{}{}/256/{{z}}/{{x}}/{{y}}/2/1_1.png",
                data.host.trim_end_matches('/'),
                frame.path
            ),
        })
        .collect())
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
    }
}
