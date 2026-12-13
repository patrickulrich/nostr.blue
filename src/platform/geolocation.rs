/// Result shape exchanged with the JS side: `{ lat, lon }` on success or
/// `{ error }` on failure. Returned as a plain JS object — the eval bridge
/// already converts it (`serde_wasm_bindgen` → `serde_json::Value`) — so no
/// `JSON.stringify` on the way out and no re-parse on the way back in.
#[cfg_attr(
    not(any(feature = "web", feature = "mobile_platform")),
    allow(dead_code)
)]
#[derive(Debug, PartialEq, serde::Deserialize)]
struct GeoPosition {
    #[serde(default)]
    lat: Option<f64>,
    #[serde(default)]
    lon: Option<f64>,
    #[serde(default)]
    error: Option<String>,
}

#[cfg_attr(
    not(any(feature = "web", feature = "mobile_platform")),
    allow(dead_code)
)]
impl GeoPosition {
    /// Decode into coordinates, surfacing the JS error message first (it is
    /// the only field present on failure), then the missing-field errors.
    fn into_coords(self) -> Result<(f64, f64), String> {
        if let Some(err) = self.error {
            return Err(err);
        }
        match (self.lat, self.lon) {
            (Some(lat), Some(lon)) => Ok((lat, lon)),
            (None, _) => Err("Missing latitude".to_string()),
            (_, None) => Err("Missing longitude".to_string()),
        }
    }
}

pub async fn get_current_position() -> Result<(f64, f64), String> {
    // The `navigator.geolocation` JS API works on both web (WASM) and mobile
    // (Android WebView). On Android, wry 0.53.5's `RustWebView` enables
    // `setGeolocationEnabled(true)` and `RustWebChromeClient` implements
    // `onGeolocationPermissionsShowPrompt` to handle the runtime permission
    // flow — so all we need here is the JS interop + the manifest permissions.
    #[cfg(any(feature = "web", feature = "mobile_platform"))]
    {
        // The script's `return` value (the resolved Promise) arrives through
        // `join`; `dioxus.send` would arrive through `recv` instead.
        let eval = dioxus::document::eval(r#"
            return await new Promise((resolve) => {
                // Exactly-once settlement: whichever of the position callback,
                // the error callback or the timeout fires first resolves the
                // Promise; `settled` makes every later firing a no-op, and
                // the timer is cleared on success so a resolved request can
                // never be followed by a spurious "timed out" error.
                let settled = false;
                let timer = null;
                const finish = (value) => {
                    if (settled) return;
                    settled = true;
                    if (timer !== null) clearTimeout(timer);
                    resolve(value);
                };
                if (!navigator.geolocation) {
                    finish({ error: "Geolocation not supported" });
                    return;
                }
                // Timeout: if the user ignores the permission prompt (or the
                // OS never shows one), the callbacks never fire and the
                // Promise — and thus the Rust future — would hang forever.
                // Resolve with an error after 15s so the caller recovers.
                timer = setTimeout(() => {
                    finish({ error: "Geolocation request timed out" });
                }, 15000);
                navigator.geolocation.getCurrentPosition(
                    (pos) => finish({ lat: pos.coords.latitude, lon: pos.coords.longitude }),
                    (err) => finish({ error: err.message })
                );
            });
        "#);
        let position: GeoPosition = eval.join().await.map_err(|e| e.to_string())?;
        position.into_coords()
    }
    #[cfg(not(any(feature = "web", feature = "mobile_platform")))]
    {
        Err("Geolocation only available on web".to_string())
    }
}

#[cfg(any(feature = "web", feature = "mobile_platform"))]
pub fn start_watch_position(_callback_id: &str) {
    let _ = dioxus::document::eval(
        r#"
        if (!navigator.geolocation) return;
        if (window._geoWatchId) navigator.geolocation.clearWatch(window._geoWatchId);
        window._geoWatchId = navigator.geolocation.watchPosition(
            (pos) => {
                window._geoWatchPos = { lat: pos.coords.latitude, lon: pos.coords.longitude };
            },
            () => {}
        );
        "#
    );
}

#[cfg(any(feature = "web", feature = "mobile_platform"))]
pub async fn get_watched_position() -> Result<(f64, f64), String> {
    let eval = dioxus::document::eval(
        r#"
        // Return the plain object, not its JSON text: the bridge serializes
        // it once. The previous `JSON.stringify` + Rust-side `to_string()`
        // serialized it twice (a JSON string literal containing JSON), so
        // every lookup of `lat`/`lon`/`error` failed with "Missing lat".
        if (window._geoWatchPos) {
            return window._geoWatchPos;
        }
        return { error: "No position yet" };
        "#,
    );
    let position: GeoPosition = eval.join().await.map_err(|e| e.to_string())?;
    position.into_coords()
}

#[cfg(not(any(feature = "web", feature = "mobile_platform")))]
pub fn start_watch_position(_callback_id: &str) {}

#[cfg(not(any(feature = "web", feature = "mobile_platform")))]
pub async fn get_watched_position() -> Result<(f64, f64), String> {
    Err("Geolocation only available on web".to_string())
}

#[cfg(test)]
mod tests {
    use super::GeoPosition;

    /// The bridge hands Rust a `serde_json::Value` of the plain JS object;
    /// `recv`/`join` decode it with `serde_json::from_value`. Pin that path
    /// for both the success and the error shape.
    #[test]
    fn decodes_success_object_from_the_bridge() {
        let position: GeoPosition =
            serde_json::from_value(serde_json::json!({ "lat": 52.52, "lon": 13.405 }))
                .expect("plain object decodes");
        assert_eq!(position.into_coords(), Ok((52.52, 13.405)));
    }

    #[test]
    fn decodes_error_object_from_the_bridge() {
        let position: GeoPosition = serde_json::from_value(serde_json::json!({
            "error": "Geolocation request timed out"
        }))
        .expect("error object decodes");
        assert_eq!(
            position.into_coords(),
            Err("Geolocation request timed out".to_string())
        );
    }

    /// The JS error message wins over any other field, and absent fields
    /// (allowed by `#[serde(default)]`) surface as specific errors rather
    /// than a panic.
    #[test]
    fn error_wins_and_missing_fields_are_reported() {
        let both = GeoPosition {
            lat: Some(1.0),
            lon: Some(2.0),
            error: Some("denied".to_string()),
        };
        assert_eq!(both.into_coords(), Err("denied".to_string()));

        let no_lat = GeoPosition {
            lat: None,
            lon: Some(2.0),
            error: None,
        };
        assert_eq!(no_lat.into_coords(), Err("Missing latitude".to_string()));

        let no_lon = GeoPosition {
            lat: Some(1.0),
            lon: None,
            error: None,
        };
        assert_eq!(no_lon.into_coords(), Err("Missing longitude".to_string()));

        let empty: GeoPosition = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(empty.into_coords(), Err("Missing latitude".to_string()));
    }
}
