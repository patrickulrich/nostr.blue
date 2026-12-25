use serde::Deserialize;

#[derive(Clone, Debug, Deserialize)]
pub struct RainviewerMaps {
    pub host: String,
    pub radar: RadarFrames,
}

#[derive(Clone, Debug, Deserialize)]
pub struct RadarFrames {
    pub past: Vec<RadarFrame>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct RadarFrame {
    pub time: u64,
    pub path: String,
}
