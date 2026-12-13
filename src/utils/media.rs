//! What a media file is, read off its name or its bytes.

/// The MIME type a file name stands for, for a file picked where the platform
/// does not say (a desktop dialog). Unknown: a stream of bytes.
#[cfg_attr(not(feature = "desktop"), allow(dead_code))]
pub fn mime_type_from_filename(filename: &str) -> &'static str {
    match filename.rsplit('.').next().map(str::to_ascii_lowercase).as_deref() {
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("mp4") => "video/mp4",
        Some("mov") => "video/quicktime",
        Some("webm") => "video/webm",
        Some("mkv") => "video/x-matroska",
        Some("mp3") => "audio/mpeg",
        Some("ogg") => "audio/ogg",
        Some("wav") => "audio/wav",
        Some("pdf") => "application/pdf",
        Some("txt") => "text/plain",
        Some("zip") => "application/zip",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_name_says_what_the_file_is_case_insensitively() {
        assert_eq!(mime_type_from_filename("Photo.JPG"), "image/jpeg");
        assert_eq!(mime_type_from_filename("clip.MOV"), "video/quicktime");
        assert_eq!(mime_type_from_filename("talk.ogg"), "audio/ogg");
        assert_eq!(mime_type_from_filename("no-extension"), "application/octet-stream");
        assert_eq!(mime_type_from_filename(".png"), "image/png");
        assert_eq!(mime_type_from_filename("archive.unknown-ext"), "application/octet-stream");
    }
}
