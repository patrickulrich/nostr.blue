use crate::stores::mostro::encrypted_attachment::AttachmentMeta;
use dioxus::prelude::*;

/// Download a Blossom blob, decrypt it with the shared key, and save the
/// plaintext locally. Returns the filename on success.
///
/// Uses the spec-compatible `decrypt_attachment` which extracts the nonce
/// from the first 12 bytes of the blob. If the blob is too short for the
/// spec format, falls back to the legacy decrypt path using the nonce
/// from `AttachmentMeta`.
pub async fn download_and_decrypt_attachment(
    att: &AttachmentMeta,
    shared_key_hex: &str,
) -> Result<String, String> {
    let key_bytes = hex::decode(shared_key_hex)
        .map_err(|e| format!("invalid shared key hex: {e}"))?;
    if key_bytes.len() != 32 {
        return Err(format!(
            "shared key must be 32 bytes, got {}",
            key_bytes.len()
        ));
    }
    let mut key = [0u8; 32];
    key.copy_from_slice(&key_bytes);

    let blob = crate::stores::media::blossom_store::download_blob(&att.blossom_url).await?;

    let plaintext = match crate::stores::mostro::encrypted_attachment::decrypt_attachment(
        &blob, &key,
    ) {
        Ok(p) => p,
        Err(spec_err) => {
            log::debug!(
                "spec decrypt failed ({spec_err}), trying legacy nonce from meta"
            );
            let nonce = att.parse_nonce().map_err(|e| {
                format!("both spec and legacy decrypt failed: nonce parse: {e}")
            })?;
            crate::stores::mostro::encrypted_attachment::decrypt_attachment_legacy(
                &blob, &nonce, &key,
            )?
        }
    };

    let fallback = format!("attachment.{}", mime_to_extension(&att.mime_type));
    let filename = sanitize_remote_filename(att.filename.as_deref().unwrap_or(""), &fallback);
    crate::platform::download::save_bytes(&filename, &plaintext, &att.mime_type)?;

    Ok(filename)
}

/// Longest sanitized remote file name we keep, in bytes.
const MAX_FILENAME_BYTES: usize = 120;

/// Turn a remote-supplied file name into a safe local file name.
///
/// The name arrives in a trade message from the counterparty, so it is
/// treated as hostile input: only the last path component survives (`/` and
/// `\` both count as separators, so `../../etc/passwd` and `a\b.txt` become
/// `passwd` and `b.txt`), control characters are removed, leading dots and
/// whitespace are dropped so the result can be neither a hidden file nor a
/// `..` segment, and the length is capped on a char boundary. `fallback`
/// is returned when nothing usable remains.
fn sanitize_remote_filename(raw: &str, fallback: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let stripped: String = base.chars().filter(|c| !c.is_control()).collect();
    let cleaned = stripped
        .trim_start_matches(|c: char| c == '.' || c.is_whitespace())
        .trim_end_matches(char::is_whitespace);
    let name = crate::utils::format::safe_slice(cleaned, MAX_FILENAME_BYTES);
    if name.is_empty() {
        fallback.to_string()
    } else {
        name.to_string()
    }
}

fn mime_to_extension(mime: &str) -> &str {
    match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "audio/mpeg" => "mp3",
        "audio/ogg" => "ogg",
        "audio/wav" => "wav",
        "application/pdf" => "pdf",
        "text/plain" => "txt",
        "application/zip" => "zip",
        _ => "bin",
    }
}

/// Standalone download button component for chat attachments. Owns its
/// own `downloading` signal to avoid rsx capture issues with mutability
/// in the parent component.
///
/// Shared between `TradeChat` and `DisputeChat` so both get
/// decrypt-on-download functionality.
#[derive(Props, Clone, PartialEq)]
pub struct AttachmentDownloadButtonProps {
    pub att: AttachmentMeta,
    pub shared_key_hex: String,
}

#[component]
pub fn AttachmentDownloadButton(props: AttachmentDownloadButtonProps) -> Element {
    let mut downloading = use_signal(|| false);
    rsx! {
        button {
            class: "text-primary hover:underline",
            disabled: *downloading.read(),
            onclick: move |_| {
                let att = props.att.clone();
                let key = props.shared_key_hex.clone();
                spawn(async move {
                    downloading.set(true);
                    match download_and_decrypt_attachment(&att, &key).await {
                        Ok(filename) => {
                            let toast = dioxus_primitives::toast::consume_toast();
                            toast.info(
                                "Downloaded".to_string(),
                                dioxus_primitives::toast::ToastOptions::new()
                                    .description(filename)
                                    .duration(std::time::Duration::from_secs(3)),
                            );
                        }
                        Err(e) => {
                            log::warn!("attachment download failed: {e}");
                            let toast = dioxus_primitives::toast::consume_toast();
                            toast.error(
                                "Download failed".to_string(),
                                dioxus_primitives::toast::ToastOptions::new()
                                    .description(e)
                                    .duration(std::time::Duration::from_secs(5)),
                            );
                        }
                    }
                    downloading.set(false);
                });
            },
            if *downloading.read() { "Downloading…" } else { "Download" }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FALLBACK: &str = "attachment.bin";

    #[test]
    fn path_components_are_stripped() {
        assert_eq!(sanitize_remote_filename("../../etc/passwd", FALLBACK), "passwd");
        assert_eq!(sanitize_remote_filename("/etc/shadow", FALLBACK), "shadow");
        assert_eq!(sanitize_remote_filename("a\\b.txt", FALLBACK), "b.txt");
        assert_eq!(sanitize_remote_filename("C:\\Users\\x\\invoice.pdf", FALLBACK), "invoice.pdf");
        assert_eq!(sanitize_remote_filename("docs/report.pdf", FALLBACK), "report.pdf");
        // Mixed separators.
        assert_eq!(sanitize_remote_filename("..\\../mixed/..\\name.txt", FALLBACK), "name.txt");
    }

    #[test]
    fn leading_dots_are_stripped() {
        assert_eq!(sanitize_remote_filename("..hidden", FALLBACK), "hidden");
        assert_eq!(sanitize_remote_filename(".bashrc", FALLBACK), "bashrc");
        // Dots and whitespace intermixed at the front all go.
        assert_eq!(sanitize_remote_filename("..  .x.txt", FALLBACK), "x.txt");
        // Nothing usable is left: fall back.
        assert_eq!(sanitize_remote_filename(".", FALLBACK), FALLBACK);
        assert_eq!(sanitize_remote_filename("..", FALLBACK), FALLBACK);
        assert_eq!(sanitize_remote_filename("dir/..", FALLBACK), FALLBACK);
    }

    #[test]
    fn control_characters_are_removed() {
        assert_eq!(sanitize_remote_filename("evil\n.txt", FALLBACK), "evil.txt");
        assert_eq!(sanitize_remote_filename("a\u{0}b\r\n.txt", FALLBACK), "ab.txt");
        assert_eq!(sanitize_remote_filename("\u{7f}\u{9f}x.txt", FALLBACK), "x.txt");
        // Only control characters: fall back.
        assert_eq!(sanitize_remote_filename("\n\r\u{0}", FALLBACK), FALLBACK);
    }

    #[test]
    fn long_names_are_capped_on_a_char_boundary() {
        // A 10 KB name.
        let long = "a".repeat(10 * 1024);
        let out = sanitize_remote_filename(&long, FALLBACK);
        assert_eq!(out.len(), MAX_FILENAME_BYTES);
        assert!(long.starts_with(&out));

        // Multibyte input: the cut must land on a char boundary (no panic)
        // and never exceed the byte cap.
        let emoji = "é".repeat(200); // 400 bytes
        let out = sanitize_remote_filename(&emoji, FALLBACK);
        assert!(out.len() <= MAX_FILENAME_BYTES);
        assert_eq!(out.len() % "é".len(), 0);
        assert!(emoji.starts_with(&out));

        let cjk = "名".repeat(200); // 600 bytes
        let out = sanitize_remote_filename(&cjk, FALLBACK);
        assert!(out.len() <= MAX_FILENAME_BYTES);
        assert_eq!(out.len() % "名".len(), 0);
        assert!(cjk.starts_with(&out));

        // A name already within the cap is untouched.
        assert_eq!(sanitize_remote_filename("photo.jpg", FALLBACK), "photo.jpg");
    }

    #[test]
    fn empty_and_missing_names_use_the_fallback() {
        assert_eq!(sanitize_remote_filename("", FALLBACK), FALLBACK);
        assert_eq!(sanitize_remote_filename("   ", FALLBACK), FALLBACK);
        assert_eq!(sanitize_remote_filename(" . ", FALLBACK), FALLBACK);
        assert_eq!(sanitize_remote_filename("dir/", FALLBACK), FALLBACK);
    }

    #[test]
    fn output_never_carries_a_separator_or_leading_dot() {
        let hostile = [
            "../../etc/passwd",
            "a\\b.txt",
            "..hidden",
            "./.",
            "/",
            "\\",
            "....//....//x",
            "..\\..\\..\\",
            "a/b\\c/d.txt",
            "…/…/…",
        ];
        for raw in hostile {
            let out = sanitize_remote_filename(raw, FALLBACK);
            assert!(!out.contains('/'), "{raw:?} -> {out:?}");
            assert!(!out.contains('\\'), "{raw:?} -> {out:?}");
            assert!(!out.starts_with('.'), "{raw:?} -> {out:?}");
            assert!(!out.is_empty(), "{raw:?} -> {out:?}");
        }
    }
}
