//! User-initiated navigation handoff. No location is sent on construction.
use nostrblue_protocol::places::Point;
pub fn geo_uri(p: Point, label: &str) -> String {
    let coords = format!("{},{}", p.lat, p.lon);
    let encoded: String = label
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect();
    format!("geo:{coords}?q={coords}({encoded})")
}
pub async fn open_geo(p: Point, label: &str) -> Result<(), String> {
    let uri = geo_uri(p, label);
    #[cfg(feature = "desktop")]
    {
        webbrowser::open(&uri)
            .or_else(|_| {
                webbrowser::open(&format!(
                    "https://www.openstreetmap.org/?mlat={}&mlon={}",
                    p.lat, p.lon
                ))
            })
            .map_err(|e| e.to_string())
    }
    #[cfg(feature = "mobile_platform")]
    {
        use crate::android_jni::*;
        with_attached_env(|env, context| {
            let class = main_activity_class(env, context)?;
            let result =
                call_static_string_method_with_string_arg(env, &class, "openGeoUri", &uri)?;
            if result == "launched" {
                Ok(())
            } else {
                Err("No GPS app available. Choose a map link instead.".into())
            }
        })
    }
    #[cfg(feature = "web")]
    {
        let js = serde_json::to_string(&uri).unwrap();
        dioxus::document::eval(&format!("window.location.href={js};return true;"))
            .await
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}
pub async fn share(title: &str, text: &str, url: &str) -> Result<(), String> {
    #[cfg(feature = "mobile_platform")]
    {
        use crate::android_jni::*;
        with_attached_env(|env, context| {
            let class = main_activity_class(env, context)?;
            let result = call_static_string_method_with_two_string_args(
                env,
                &class,
                "shareLocationText",
                title,
                &format!("{text}\n{url}"),
            )?;
            if result == "launched" {
                Ok(())
            } else {
                Err("Could not open sharing. Copy the link instead.".into())
            }
        })
    }
    #[cfg(not(feature = "mobile_platform"))]
    {
        let data = serde_json::to_string(&serde_json::json!({"title":title,"text":text,"url":url}))
            .unwrap();
        let ok=dioxus::document::eval(&format!("try {{ await navigator.share({data}); return true }} catch(e) {{return e.name==='AbortError'}}")).await;
        if ok.is_ok_and(|v| v == true) {
            Ok(())
        } else {
            Err("Sharing unavailable. Copy the link instead.".into())
        }
    }
}
#[cfg(test)]
mod tests {
    #[test]
    fn label_encoding() {
        assert_eq!(
            super::geo_uri(super::Point { lat: 1., lon: 2. }, "A & B)"),
            "geo:1,2?q=1,2(A%20%26%20B%29)"
        )
    }
}
