//! Saving a file for the user — the single download path.
//!
//! On web a download is a Blob, an object URL and a click on an anchor. The
//! URL is revoked only after the browser has had time to start the download:
//! revoked in the same tick, the Blob is torn down first and the download
//! silently never starts (Safari and Firefox). Every web download goes
//! through [`trigger_blob_download`] so none reverts to a synchronous revoke.
//!
//! On desktop a save dialog is opened and the file written to disk; on
//! Android the file is handed to the system through the JNI bridge.

#[cfg(feature = "web")]
use wasm_bindgen::JsCast;

/// Open a native desktop file-picker dialog with an optional `(label, extensions)` filter.
#[cfg(feature = "desktop")]
pub fn pick_file_dialog(
    title: &str,
    filter: Option<(&str, &[&str])>,
) -> Option<std::path::PathBuf> {
    let mut dialog = rfd::FileDialog::new().set_title(title);
    if let Some((name, extensions)) = filter {
        dialog = dialog.add_filter(name, extensions);
    }
    dialog.pick_file()
}

/// Open a native desktop multi-file picker dialog off the UI executor via
/// `tokio::task::spawn_blocking`.
#[cfg(feature = "desktop")]
pub async fn pick_files_dialog(
    title: &str,
    filter: Option<(&str, &[&str])>,
) -> Vec<std::path::PathBuf> {
    let title = title.to_string();
    let owned_filter = filter.map(|(name, exts)| {
        (
            name.to_string(),
            exts.iter().map(|e| (*e).to_string()).collect::<Vec<_>>(),
        )
    });
    tokio::task::spawn_blocking(move || {
        let mut dialog = rfd::FileDialog::new().set_title(&title);
        if let Some((ref name, ref exts)) = owned_filter {
            let refs: Vec<&str> = exts.iter().map(String::as_str).collect();
            dialog = dialog.add_filter(name, &refs);
        }
        dialog.pick_files().unwrap_or_default()
    })
    .await
    .unwrap_or_default()
}

/// Save text content to a file with the given MIME type. On web, triggers a
/// browser download. On desktop, opens a save dialog. On mobile (Android),
/// triggers a Share Intent.
///
/// An error means the file was not handed over (the web DOM steps failed, the
/// dialog was cancelled, the write failed, or the Android bridge reported one).
pub fn save_file(filename: &str, content: &str, mime_type: &str) -> Result<(), String> {
    #[cfg(feature = "web")]
    {
        download_blob(filename, content, mime_type)
    }
    #[cfg(feature = "desktop")]
    {
        // The save dialog's file name carries the type; the desktop arm has
        // no use for the MIME type itself.
        let _ = mime_type;
        let path = rfd::FileDialog::new()
            .set_file_name(filename)
            .save_file()
            .ok_or_else(|| "Save cancelled".to_string())?;
        std::fs::write(&path, content).map_err(|e| e.to_string())
    }
    #[cfg(feature = "mobile_platform")]
    {
        crate::download_file(filename, content.as_bytes(), mime_type)
            .map_err(|e| format!("Download failed: {}", e))
    }
}

/// Save sensitive secret-bearing text (such as a SIP-0003 sub-seed token or
/// ephemeral multisig paper-backup sheet) with owner-only permissions.
///
/// - **Desktop**: opens a save dialog and writes via `storage::write_private_file`
///   (`0o600` atomic temp + `sync_all` + `rename` so the secret never exists with
///   world/group-readable permissions).
/// - **Web**: triggers a local browser Blob download (`create_object_url` + delayed revoke).
/// - **Android (`mobile_platform`)**: intentionally refused — raw secrets must never
///   be routed through `Intent.ACTION_SEND` / `cacheDir/shared`; use QR or Copy instead.
pub fn save_private_file(filename: &str, content: &str, mime_type: &str) -> Result<(), String> {
    #[cfg(feature = "web")]
    {
        download_blob(filename, content, mime_type)
    }
    #[cfg(feature = "desktop")]
    {
        let _ = mime_type;
        let path = rfd::FileDialog::new()
            .set_file_name(filename)
            .save_file()
            .ok_or_else(|| "Save cancelled".to_string())?;
        crate::storage::write_private_file(&path, content.as_bytes()).map_err(|e| e.to_string())
    }
    #[cfg(feature = "mobile_platform")]
    {
        let _ = (filename, content, mime_type);
        Err(
            "Raw secret file export is disabled on Android for security; use QR code or Copy instead."
                .to_string(),
        )
    }
}

/// Save raw bytes to a file (for decrypted attachment downloads). Same
/// platform dispatch as [`save_file`] but takes `&[u8]` instead of `&str` so
/// binary content (images, PDFs) is handled correctly.
pub fn save_bytes(filename: &str, content: &[u8], mime_type: &str) -> Result<(), String> {
    #[cfg(feature = "web")]
    {
        let parts = js_sys::Array::new();
        parts.push(&js_sys::Uint8Array::from(content));
        let blob = web_sys::Blob::new_with_u8_array_sequence_and_options(
            &parts,
            &blob_options(mime_type)?.unchecked_into(),
        )
        .map_err(|e| format!("Failed to create blob: {:?}", e))?;
        trigger_blob_download(filename, &blob)
    }
    #[cfg(feature = "desktop")]
    {
        let _ = mime_type;
        let path = rfd::FileDialog::new()
            .set_file_name(filename)
            .save_file()
            .ok_or_else(|| "Save cancelled".to_string())?;
        std::fs::write(&path, content).map_err(|e| e.to_string())
    }
    #[cfg(feature = "mobile_platform")]
    {
        crate::download_file(filename, content, mime_type)
            .map_err(|e| format!("Download failed: {}", e))
    }
}

/// Trigger a browser download for text content: create a Blob of `mime_type`,
/// point an anchor at its object URL, and click it.
#[cfg(feature = "web")]
pub fn download_blob(filename: &str, content: &str, mime_type: &str) -> Result<(), String> {
    let parts = js_sys::Array::new();
    parts.push(&wasm_bindgen::JsValue::from_str(content));
    let blob = web_sys::Blob::new_with_str_sequence_and_options(
        &parts,
        &blob_options(mime_type)?.unchecked_into(),
    )
    .map_err(|e| format!("Failed to create blob: {:?}", e))?;
    trigger_blob_download(filename, &blob)
}

/// The `{ type: mime_type }` argument of the Blob constructors.
#[cfg(feature = "web")]
fn blob_options(mime_type: &str) -> Result<js_sys::Object, String> {
    let options = js_sys::Object::new();
    js_sys::Reflect::set(&options, &"type".into(), &mime_type.into())
        .map_err(|e| format!("Failed to set blob type: {:?}", e))?;
    Ok(options)
}

// ─── Object URLs: created and released here, nowhere else ───────────────
//
// An object URL that is never revoked leaks its Blob for the life of the
// document; one revoked too early makes what it feeds silently fail (a
// download on Safari and Firefox, a preview that never paints). Both are
// mistakes in the lifetime, so the lifetime has one owner.

/// An object URL for `bytes` — a preview, not a download. The caller keeps
/// the URL and releases it with [`revoke_object_url`] once the preview goes
/// away. `None` off the web.
pub fn create_object_url(bytes: &[u8], mime_type: &str) -> Option<String> {
    #[cfg(feature = "web")]
    {
        let parts = js_sys::Array::new();
        parts.push(&js_sys::Uint8Array::from(bytes));
        let options = web_sys::BlobPropertyBag::new();
        options.set_type(mime_type);
        let blob = web_sys::Blob::new_with_u8_array_sequence_and_options(&parts, &options)
            .ok()?;
        object_url_of(&blob)
    }
    #[cfg(not(feature = "web"))]
    {
        let _ = (bytes, mime_type);
        None
    }
}

/// Release an object URL from [`create_object_url`]. A no-op for `None` and
/// off the web, so a caller need not know whether there was a preview.
pub fn revoke_object_url(url: Option<&str>) {
    #[cfg(feature = "web")]
    if let Some(url) = url {
        let _ = web_sys::Url::revoke_object_url(url);
    }
    #[cfg(not(feature = "web"))]
    let _ = url;
}

/// The one place a Blob becomes an object URL.
#[cfg(feature = "web")]
fn object_url_of(blob: &web_sys::Blob) -> Option<String> {
    web_sys::Url::create_object_url_with_blob(blob).ok()
}

/// The one web download: object URL for `blob`, a hidden anchor, a click,
/// deferred revoke.
///
/// Failures are returned, not logged and swallowed, so a caller that reports
/// them to the user can. The object URL is revoked immediately when the
/// download never started, and only later (see [`revoke_object_url_later`])
/// once the click has fired.
#[cfg(feature = "web")]
fn trigger_blob_download(filename: &str, blob: &web_sys::Blob) -> Result<(), String> {
    let window = web_sys::window().ok_or("No window available for download")?;
    let document = window
        .document()
        .ok_or("No document available for download")?;
    let body = document
        .body()
        .ok_or("No document body available for download")?;

    let url = object_url_of(blob).ok_or("Failed to create object URL")?;

    // From here the object URL exists: every failure before the click must
    // revoke it, or the Blob leaks for the life of the page.
    let prepared = (|| -> Result<web_sys::Element, String> {
        let anchor = document
            .create_element("a")
            .map_err(|e| format!("Failed to create the download link: {:?}", e))?;
        anchor
            .set_attribute("href", &url)
            .map_err(|e| format!("Failed to set the link target: {:?}", e))?;
        anchor
            .set_attribute("download", filename)
            .map_err(|e| format!("Failed to set the download name: {:?}", e))?;
        anchor
            .set_attribute("style", "display:none;")
            .map_err(|e| format!("Failed to hide the download link: {:?}", e))?;
        Ok(anchor)
    })();
    let anchor = match prepared {
        Ok(anchor) => anchor,
        Err(e) => {
            revoke_object_url(Some(&url));
            return Err(e);
        }
    };

    body.append_child(&anchor).map_err(|e| {
        revoke_object_url(Some(&url));
        format!("Failed to attach the download link: {:?}", e)
    })?;

    // Use the generic `HTMLElement::click` rather than going through
    // `Reflect::get("click")`: the method exists on every element.
    if let Ok(element) = wasm_bindgen::JsCast::dyn_into::<web_sys::HtmlElement>(anchor.clone()) {
        element.click();
    }
    let _ = body.remove_child(&anchor);

    revoke_object_url_later(url);
    Ok(())
}

/// How long a blob object URL outlives the `click()` that starts its
/// download.
///
/// The browser begins the download asynchronously after the anchor click;
/// revoking the URL in the same tick tears the blob down before the fetch
/// starts, so the download silently never happens.
#[cfg(feature = "web")]
pub const OBJECT_URL_REVOKE_DELAY_MS: u32 = 1_000;

/// Revoke a blob object URL once the download it feeds has had time to
/// start (see [`OBJECT_URL_REVOKE_DELAY_MS`]).
///
/// The `Timeout` is forgotten on purpose: its `Drop` cancels the callback,
/// so keeping it would defeat the deferral.
#[cfg(feature = "web")]
pub fn revoke_object_url_later(url: String) {
    #[allow(
        clippy::disallowed_methods,
        reason = "the platform layer owns timers; this one is callback-style, with no wrapper of its own"
    )]
    gloo_timers::callback::Timeout::new(OBJECT_URL_REVOKE_DELAY_MS, move || {
        revoke_object_url(Some(&url));
    })
    .forget();
}

/// Open the browser's print dialog, which offers "Save as PDF".
#[cfg(feature = "web")]
pub fn trigger_print() {
    if let Some(window) = web_sys::window() {
        let _ = window.print();
    }
}

#[cfg(all(test, feature = "web"))]
mod tests {
    use super::*;

    /// The revoke delay must be long enough for the browser to start the
    /// download (so never zero / same-tick) and short enough that blob
    /// memory is actually reclaimed.
    /// Compile-time-checked invariants (const block): clippy's
    /// assertions_on_constants — fails the build, not just the test.
    #[test]
    fn test_object_url_revoke_delay_is_deferred_but_bounded() {
        const {
            assert!(OBJECT_URL_REVOKE_DELAY_MS >= 500);
            assert!(OBJECT_URL_REVOKE_DELAY_MS <= 5_000);
        }
    }
}
