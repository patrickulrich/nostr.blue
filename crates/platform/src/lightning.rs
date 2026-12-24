//! Opening and paying Lightning invoices, on whichever of WebLN or the
//! system's `lightning:` handler the platform has.

/// Open `invoice` in the user's wallet via the system's `lightning:` URI handler.
///
/// Rejects malformed or scheme-injected strings before constructing the URI.
pub async fn open_lightning_invoice(invoice: &str) -> Result<(), String> {
    let clean = sanitize_bolt11_syntax(invoice)?;

    #[cfg(feature = "web")]
    {
        open_lightning_invoice_web(&clean).await
    }

    #[cfg(feature = "desktop")]
    {
        let uri = format!("lightning:{clean}");
        webbrowser::open(&uri)
            .map(|_| ())
            .map_err(|error| format!("Failed to open Lightning wallet: {error}"))
    }

    #[cfg(all(feature = "mobile_platform", feature = "external_payment_uris"))]
    {
        let uri = format!("lightning:{clean}");
        crate::mobile::open_lightning_uri(&uri)
    }

    #[cfg(all(feature = "mobile_platform", not(feature = "external_payment_uris")))]
    {
        let _ = clean;
        Err("External wallet app handoff is disabled in this build — copy or scan the QR code instead".to_string())
    }

    #[cfg(not(any(feature = "web", feature = "desktop", feature = "mobile_platform")))]
    {
        let _ = clean;
        Err("Lightning invoice opening is not supported on this platform".to_string())
    }
}

/// Whether the page has a WebLN provider — a wallet extension such as Alby —
/// so that an invoice can be paid without leaving the page.
pub fn webln_available() -> bool {
    #[cfg(feature = "web")]
    {
        web_sys::window().is_some_and(|window| {
            js_sys::Reflect::has(&wasm_bindgen::JsValue::from(window), &"webln".into())
                .unwrap_or(false)
        })
    }
    #[cfg(not(feature = "web"))]
    {
        false
    }
}

/// Pay `invoice` through WebLN. Fails when the page has no provider or the
/// user dismisses the wallet's prompt; a caller then offers the invoice
/// itself ([`open_lightning_invoice`], a QR code, a copy button).
pub async fn pay_webln(invoice: &str) -> Result<(), String> {
    pay_webln_preimage(invoice).await.map(|_| ())
}

/// Reject malformed or scheme-injected strings before opening a `lightning:` URI
/// or forwarding an invoice to WebLN.
fn sanitize_bolt11_syntax(invoice: &str) -> Result<String, String> {
    let trimmed = invoice.trim();
    let stripped = trimmed
        .strip_prefix("lightning:")
        .or_else(|| trimmed.strip_prefix("LIGHTNING:"))
        .unwrap_or(trimmed)
        .trim();
    if stripped.is_empty() || stripped.len() > 4096 {
        return Err("Invalid Lightning invoice length".to_string());
    }
    let lower = stripped.to_ascii_lowercase();
    if !(lower.starts_with("lnbc")
        || lower.starts_with("lntb")
        || lower.starts_with("lnbcrt")
        || lower.starts_with("lntbs"))
    {
        return Err("Invalid Lightning invoice prefix (expected BOLT11 lnbc/lntb/lnbcrt/lntbs)".to_string());
    }
    if !stripped.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err("Invalid characters in Lightning invoice".to_string());
    }
    Ok(stripped.to_string())
}

#[cfg(feature = "web")]
async fn open_lightning_invoice_web(invoice: &str) -> Result<(), String> {
    let clean = sanitize_bolt11_syntax(invoice)?;
    let window = web_sys::window().ok_or_else(|| "No window".to_string())?;
    let uri = format!("lightning:{clean}");
    window
        .open_with_url(&uri)
        .map_err(|error| format!("Failed to open Lightning wallet: {error:?}"))?;
    Ok(())
}

/// The page's WebLN provider.
#[cfg(feature = "web")]
fn webln_provider() -> Result<wasm_bindgen::JsValue, String> {
    use wasm_bindgen::JsValue;

    let window = web_sys::window().ok_or_else(|| "No window".to_string())?;
    let webln = js_sys::Reflect::get(&JsValue::from(window), &"webln".into())
        .map_err(|error| format!("Failed to inspect WebLN: {error:?}"))?;
    if webln.is_undefined() || webln.is_null() {
        return Err("No WebLN provider available".to_string());
    }
    Ok(webln)
}

/// Ask the provider to enable itself and to pay `invoice`; its answer is the
/// value the payment resolved to.
#[cfg(feature = "web")]
async fn webln_send_payment_web(invoice: &str) -> Result<wasm_bindgen::JsValue, String> {
    use js_sys::{Function, Promise, Reflect};
    use wasm_bindgen::{JsCast, JsValue};
    use wasm_bindgen_futures::JsFuture;

    let webln = webln_provider()?;
    let enable_fn = Reflect::get(&webln, &JsValue::from_str("enable"))
        .map_err(|error| format!("Failed to read WebLN enable(): {error:?}"))?
        .dyn_into::<Function>()
        .map_err(|_| "WebLN enable() is not callable".to_string())?;
    let enable_promise = enable_fn
        .call0(&webln)
        .map_err(|error| format!("WebLN enable() failed to start: {error:?}"))?
        .dyn_into::<Promise>()
        .map_err(|_| "WebLN enable() did not return a Promise".to_string())?;
    JsFuture::from(enable_promise)
        .await
        .map_err(|error| cancelled_or("WebLN enable() failed", error))?;

    let send_payment_fn = Reflect::get(&webln, &JsValue::from_str("sendPayment"))
        .map_err(|error| format!("Failed to read WebLN sendPayment(): {error:?}"))?
        .dyn_into::<Function>()
        .map_err(|_| "WebLN sendPayment() is not callable".to_string())?;
    let send_payment_promise = send_payment_fn
        .call1(&webln, &JsValue::from_str(invoice))
        .map_err(|error| format!("WebLN sendPayment() failed to start: {error:?}"))?
        .dyn_into::<Promise>()
        .map_err(|_| "WebLN sendPayment() did not return a Promise".to_string())?;
    JsFuture::from(send_payment_promise)
        .await
        .map_err(|error| cancelled_or("WebLN payment failed", error))
}

/// A wallet says that the user closed its prompt in a few ways; one sentence
/// for all of them.
#[cfg(feature = "web")]
fn cancelled_or(what: &str, error: wasm_bindgen::JsValue) -> String {
    let text = format!("{error:?}");
    if text.contains("Prompt was closed") || text.contains("User rejected") {
        "Payment cancelled by user".to_string()
    } else {
        format!("{what}: {text}")
    }
}

/// Pay a BOLT11 invoice through WebLN and return the payment **preimage**
/// (needed as the BUD-07 `X-Lightning` proof on the retry request).
///
/// Unlike [`open_lightning_invoice`], this fails when no WebLN provider is
/// available — a preimage cannot be obtained from an external wallet, so
/// callers fall back to QR/manual payment instead.
pub async fn pay_webln_preimage(invoice: &str) -> Result<String, String> {
    let clean = sanitize_bolt11_syntax(invoice)?;

    #[cfg(feature = "web")]
    {
        use js_sys::Reflect;
        use wasm_bindgen::JsValue;

        let result = webln_send_payment_web(&clean).await?;
        let preimage = Reflect::get(&result, &JsValue::from_str("preimage"))
            .map_err(|error| format!("WebLN result missing preimage: {error:?}"))?;
        let preimage = preimage
            .as_string()
            .filter(|s| !s.is_empty())
            .ok_or("WebLN returned no preimage")?;
        if !preimage.bytes().all(|b| b.is_ascii_hexdigit()) || preimage.len() != 64 {
            return Err("WebLN returned an invalid preimage".to_string());
        }
        Ok(preimage)
    }

    #[cfg(not(feature = "web"))]
    {
        let _ = clean;
        Err("WebLN payments are only available on the web build".to_string())
    }
}
