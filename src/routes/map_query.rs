pub use nostrblue_core::map_query::MapQuery;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::routes::Route;
    use nostrblue_protocol::places::Point;

    #[cfg(feature = "scripture")]
    #[test]
    fn scripture_links_preserve_context_and_coordinates() {
        for place in [
            None,
            Some((Point::new(40.7, 24.3).unwrap(), "Macedonia & Philippi")),
        ] {
            let query = MapQuery::scripture("eng_web", "ACT", 16, place);
            let route = Route::Maps { query };
            assert_eq!(route.to_string().parse::<Route>().unwrap(), route);
        }
    }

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
        let geo = Route::Maps {
            query: MapQuery::geohash("9q8yy")
                .with_label("San Francisco & Bay")
                .with_naddr("naddr1example")
                .with_directions(),
        };
        assert_eq!(geo.to_string().parse::<Route>().unwrap(), geo);
        let bad_geo = MapQuery::geohash("invalid!");
        assert!(bad_geo.g.is_none());
        let search = Route::Maps {
            query: MapQuery::search("123 Main St").with_label("HQ"),
        };
        assert_eq!(search.to_string().parse::<Route>().unwrap(), search);
    }
}
