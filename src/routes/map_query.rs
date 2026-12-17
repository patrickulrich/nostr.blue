use crate::stores::map_store::MapLayer;
use nostrblue_protocol::places::{Bounds, OsmId, Point};
use nostrblue_services_api::routing::RouteProfile;
use std::fmt;
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MapQuery(pub Box<Parameters>);
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Parameters {
    pub layer: Option<Vec<MapLayer>>,
    pub point: Option<Point>,
    pub z: Option<u8>,
    pub g: Option<String>,
    pub q: Option<String>,
    pub label: Option<String>,
    pub naddr: Option<String>,
    pub osm: Option<OsmId>,
    pub list: Option<String>,
    pub dir: bool,
    pub profile: Option<RouteProfile>,
    pub mode: Option<String>,
    pub scope: Option<String>,
    pub book: Option<String>,
    pub ch: Option<u32>,
    pub tr: Option<String>,
}
impl std::ops::Deref for MapQuery {
    type Target = Parameters;
    fn deref(&self) -> &Parameters {
        &self.0
    }
}
impl MapQuery {
    pub fn layers(layer: Vec<MapLayer>) -> Self {
        Self(Box::new(Parameters {
            layer: Some(layer),
            ..Default::default()
        }))
    }
    pub fn pin(p: Point, label: String) -> Self {
        Self(Box::new(Parameters {
            point: Some(p),
            label: Some(label),
            ..Default::default()
        }))
    }
}
impl dioxus::router::FromQuery for MapQuery {
    fn from_query(s: &str) -> Self {
        let mut p = Parameters::default();
        let (mut lat, mut lon) = (None, None);
        for (k, v) in url::form_urlencoded::parse(s.as_bytes()) {
            match k.as_ref() {
                "layer" => {
                    p.layer = Some(
                        v.split(',')
                            .filter_map(|l| {
                                serde_json::from_value(serde_json::Value::String(l.to_string()))
                                    .ok()
                            })
                            .collect(),
                    )
                }
                "lat" => lat = v.parse().ok(),
                "lon" => lon = v.parse().ok(),
                "z" => p.z = v.parse::<i32>().ok().map(|n| n.clamp(2, 19) as u8),
                "g" if Bounds::decode(&v).is_some() => p.g = Some(v.into_owned()),
                "osm" => p.osm = v.parse().ok(),
                "dir" => p.dir = v == "1",
                "profile" => p.profile = RouteProfile::parse(&v),
                "ch" => p.ch = v.parse().ok(),
                "q" => p.q = Some(v.into_owned()),
                "label" => p.label = Some(v.into_owned()),
                "naddr" => p.naddr = Some(v.into_owned()),
                "list" => p.list = Some(v.into_owned()),
                "mode" => p.mode = Some(v.into_owned()),
                "scope" => p.scope = Some(v.into_owned()),
                "book" => p.book = Some(v.into_owned()),
                "tr" => p.tr = Some(v.into_owned()),
                _ => {}
            }
        }
        p.point = lat.zip(lon).and_then(|(a, b)| Point::new(a, b));
        Self(Box::new(p))
    }
}
impl fmt::Display for MapQuery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut pairs = vec![];
        if let Some(l) = &self.layer {
            let names = l
                .iter()
                .map(|t| {
                    serde_json::to_value(t)
                        .unwrap()
                        .as_str()
                        .unwrap()
                        .to_string()
                })
                .collect::<Vec<_>>();
            pairs.push(format!("layer={}", names.join(",")));
        }
        if let Some(p) = self.point {
            pairs.push(format!("lat={}&lon={}", p.lat, p.lon))
        }
        if let Some(z) = self.z {
            pairs.push(format!("z={z}"))
        }
        if let Some(ch) = self.ch {
            pairs.push(format!("ch={ch}"))
        }
        if let Some(id) = &self.osm {
            pairs.push(format!("osm={}", &id.to_string()[4..]))
        }
        if self.dir {
            pairs.push("dir=1".into())
        }
        if let Some(profile) = self.profile {
            pairs.push(format!("profile={}", profile.name()))
        }
        for (k, v) in [
            ("g", &self.g),
            ("q", &self.q),
            ("label", &self.label),
            ("naddr", &self.naddr),
            ("list", &self.list),
            ("scope", &self.scope),
            ("mode", &self.mode),
            ("tr", &self.tr),
            ("book", &self.book),
        ] {
            // Dioxus percent-decodes the complete query before FromQuery splits its fields.
            if let Some(v) = v {
                pairs.push(format!(
                    "{k}={}",
                    urlencoding::encode(v).replace('%', "%25")
                ))
            }
        }
        f.write_str(&pairs.join("&"))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes::Route;
    #[test]
    fn map_links() {
        let r = Route::Maps {
            query: MapQuery::pin(Point::new(1., -3.).unwrap(), "A+B & café=#%".into()),
        };
        assert_eq!(r.to_string().parse::<Route>().unwrap(), r);
        let Route::MapAlias { query } = "/map?layer=places,btcmap&lat=NaN&lon=2&g=bad!&z=51"
            .parse()
            .unwrap()
        else {
            panic!()
        };
        assert!(query.point.is_none() && query.g.is_none());
        assert_eq!(query.z, Some(19));
        assert_eq!(query.layer.as_ref().unwrap().len(), 2);
    }
}
