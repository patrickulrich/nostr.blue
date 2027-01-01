use lru::LruCache;
use serde::{Deserialize, Serialize};
use std::num::NonZeroUsize;
use std::sync::{LazyLock, Mutex};

/// Process-wide non-reactive LRU cache for fetched Open Graph metadata.
///
/// Each `LinkPreview` owns its own local `Signal<Option<UrlMetadata>>`; keeping
/// the shared cache outside Dioxus signals avoids O(N) fan-out re-renders
/// across every mounted link preview whenever any single URL resolves, and
/// lets background tasks / unit tests access it without a Dioxus runtime.
static URL_METADATA_CACHE: LazyLock<Mutex<LruCache<String, UrlMetadata>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(NonZeroUsize::new(200).unwrap())));

/// Metadata extracted from a URL
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct UrlMetadata {
    /// Page title (from og:title, twitter:title, or <title>)
    pub title: Option<String>,
    /// Page description (from og:description, twitter:description, or meta description)
    pub description: Option<String>,
    /// Main image URL (from og:image, twitter:image)
    pub image: Option<String>,
    /// Site name (from og:site_name)
    pub site_name: Option<String>,
    /// URL that was fetched (may differ from requested if redirected)
    pub url: String,
}

pub fn get_cached_url_metadata(url: &str) -> Option<UrlMetadata> {
    URL_METADATA_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peek(url)
        .cloned()
}

pub fn cache_url_metadata(url: &str, meta: &UrlMetadata) {
    URL_METADATA_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .put(url.to_string(), meta.clone());
}

/// Clear all cached Open Graph metadata (called on account logout/switch so
/// cached entries from a previous account cannot leak across sessions).
pub fn clear_url_metadata_cache() {
    URL_METADATA_CACHE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

/// Maximum bytes of an HTML document read for metadata extraction.
///
/// Open Graph and Twitter tags live in the document head; a body past this
/// size is a download the remote server is pushing, not a page to parse.
/// Enforced twice per fetch: once on the server-declared `Content-Length`
/// before any body is read, and again by a running counter for chunked or
/// mis-declared responses.
pub const MAX_METADATA_HTML_BYTES: usize = 1024 * 1024;

/// Whether a server-declared `Content-Length` is acceptable for a metadata
/// fetch. `None` (no header, e.g. chunked) is acceptable: the running
/// [`ByteBudget`] bounds the read instead.
fn declared_length_acceptable(declared: Option<u64>) -> bool {
    declared.is_none_or(|len| len <= MAX_METADATA_HTML_BYTES as u64)
}

/// Running byte budget for a streamed body. The counter never advances past
/// [`MAX_METADATA_HTML_BYTES`]: the first chunk that would cross the cap
/// pins it there and reports an error, and later chunks change nothing.
#[derive(Debug, Default)]
struct ByteBudget {
    received: usize,
}

impl ByteBudget {
    /// Account for a chunk. `Ok` carries the new total; `Err` once the cap
    /// would be exceeded.
    fn add(&mut self, chunk_len: usize) -> Result<usize, String> {
        let next = self.received.saturating_add(chunk_len);
        if next > MAX_METADATA_HTML_BYTES {
            self.received = MAX_METADATA_HTML_BYTES;
            return Err(format!(
                "Page exceeds the {}-byte metadata limit",
                MAX_METADATA_HTML_BYTES
            ));
        }
        self.received = next;
        Ok(self.received)
    }
}

/// Maximum redirect hops followed on native metadata fetches.
#[cfg(not(target_arch = "wasm32"))]
const MAX_METADATA_REDIRECTS: usize = 5;

/// Validate an already-parsed or raw metadata target URL: `https`, no embedded
/// credentials, public host, and `.onion` permitted ONLY when `allow_onion` is
/// `true` (active native Tor/SOCKS5 proxy).
fn is_allowed_metadata_url(url: &str, allow_onion: bool) -> bool {
    if url.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace()) {
        return false;
    }
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    if parsed
        .host_str()
        .is_some_and(nostrblue_platform::http::is_onion_host)
        && !allow_onion
    {
        return false;
    }
    nostrblue_protocol::validation::is_public_media_url(url)
}

/// Resolve the fetch target for a metadata request and apply the public
/// media rule (`https`, no embedded credentials, public host, no clearnet
/// `.onion` DNS leaks). Pure when given explicit `allow_onion`.
fn metadata_target_url_with_proxy(url: &str, allow_onion: bool) -> Result<String, String> {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err("Refusing to fetch metadata from a non-public or non-HTTPS URL".to_string());
    }
    let full_url = if trimmed.starts_with("https://") {
        trimmed.to_string()
    } else if let Some(stripped) = trimmed.strip_prefix("http://") {
        format!("https://{}", stripped)
    } else {
        format!("https://{}", trimmed)
    };
    if !is_allowed_metadata_url(&full_url, allow_onion) {
        return Err("Refusing to fetch metadata from a non-public or non-HTTPS URL".to_string());
    }
    Ok(full_url)
}

fn metadata_target_url(url: &str) -> Result<String, String> {
    metadata_target_url_with_proxy(url, nostrblue_platform::http::is_proxy_active())
}

/// Fetch metadata from a URL by parsing HTML meta tags
///
/// This function fetches the HTML content and extracts Open Graph tags,
/// Twitter Card tags, and standard HTML meta tags. The read is bounded by
/// [`MAX_METADATA_HTML_BYTES`].
///
/// # Arguments
/// * `url` - The URL to fetch metadata from (with or without https://)
///
/// # Returns
/// * `Ok(UrlMetadata)` - Extracted metadata (fields may be None if not found)
/// * `Err(String)` - Error message if the target is refused, or fetch/parse fails
pub async fn fetch_url_metadata(url: String) -> Result<UrlMetadata, String> {
    let full_url = metadata_target_url(&url)?;
    log::info!("Fetching metadata for URL: {}", full_url);
    let html = fetch_html(&full_url).await?;
    let metadata = parse_html_metadata(&html, full_url);
    log::info!(
        "Extracted metadata: title={:?}, description={:?}, image={:?}",
        metadata
            .title
            .as_ref()
            .map(|s| s.chars().take(50).collect::<String>()),
        metadata
            .description
            .as_ref()
            .map(|s| s.chars().take(50).collect::<String>()),
        metadata.image.is_some()
    );
    cache_url_metadata(&url, &metadata);
    Ok(metadata)
}

/// Fetch HTML content with a platform-safe request timeout and native
/// per-hop DNS-rebinding IP pinning (`resolve_and_validate_public_host` +
/// `pinned_http_client`).
async fn fetch_html(url: &str) -> Result<String, String> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let allow_onion = nostrblue_platform::http::is_proxy_active();
        let mut current = url::Url::parse(url).map_err(|e| format!("Invalid URL: {e}"))?;
        for hop in 0..=MAX_METADATA_REDIRECTS {
            if !is_allowed_metadata_url(current.as_str(), allow_onion) {
                return Err("Redirected to a non-public or non-HTTPS URL".to_string());
            }
            let host = current
                .host_str()
                .ok_or_else(|| "Metadata URL missing host".to_string())?;
            let client = if nostrblue_platform::http::is_onion_host(host) {
                nostrblue_platform::http::pinned_http_client(
                    host,
                    &[],
                    false,
                    nostrblue_platform::http::REQUEST_TIMEOUT,
                )?
            } else {
                let port = current
                    .port_or_known_default()
                    .ok_or_else(|| "Metadata URL missing port".to_string())?;
                let addrs = nostrblue_platform::http::resolve_and_validate_public_host(
                    host,
                    port,
                    nostrblue_protocol::validation::is_non_public_ip,
                )
                .await?;
                nostrblue_platform::http::pinned_http_client(
                    host,
                    &addrs,
                    false,
                    nostrblue_platform::http::REQUEST_TIMEOUT,
                )?
            };
            let response = nostrblue_platform::http::send_with_timeout(
                client.get(current.as_str()),
                "fetch URL metadata",
            )
            .await?;
            if response.status().is_redirection() {
                if hop == MAX_METADATA_REDIRECTS {
                    return Err("Too many redirects while fetching URL metadata".to_string());
                }
                let loc = response
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|v| v.to_str().ok())
                    .ok_or_else(|| "Redirect response missing Location header".to_string())?;
                if loc.bytes().any(|b| b.is_ascii_control()) {
                    return Err("Redirect Location header contains control characters".to_string());
                }
                let next = current
                    .join(loc.trim())
                    .map_err(|e| format!("Invalid redirect target URL: {e}"))?;
                if next.scheme() != "https" {
                    return Err("Blocked insecure HTTPS-to-HTTP redirect downgrade".to_string());
                }
                current = next;
                continue;
            }
            return read_html_bounded(response).await;
        }
        Err("Too many redirects while fetching URL metadata".to_string())
    }
    #[cfg(target_arch = "wasm32")]
    {
        let client = nostrblue_platform::http::http_client()
            .map_err(|e| format!("HTTP client init failed: {}", e))?;
        let response =
            nostrblue_platform::http::send_with_timeout(client.get(url), "fetch URL metadata")
                .await?;
        read_html_bounded(response).await
    }
}

/// Status, redirect-target, content-type and size checks, then a bounded
/// streamed read. Shared by both platforms (the same `reqwest::Response`
/// API on wasm and native).
///
/// The body is never read whole: the declared length is checked before the
/// first byte, and every chunk is accounted against a [`ByteBudget`] so a
/// chunked or mis-declared response is cut off at the cap.
async fn read_html_bounded(response: reqwest::Response) -> Result<String, String> {
    use futures::StreamExt;

    if !response.status().is_success() {
        return Err(format!("HTTP error: {}", response.status()));
    }
    // The browser follows redirects on our behalf; the document actually
    // landed on must pass the same rule as the request URL.
    if !is_allowed_metadata_url(
        response.url().as_str(),
        nostrblue_platform::http::is_proxy_active(),
    ) {
        return Err("Redirected to a non-public or non-HTTPS URL".to_string());
    }
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !content_type.contains("text/html") {
        return Err(format!("Not an HTML page (content-type: {})", content_type));
    }
    let declared = response.content_length();
    if !declared_length_acceptable(declared) {
        return Err(format!(
            "Page too large for metadata (declared {} bytes; limit {} bytes)",
            declared.unwrap_or(0),
            MAX_METADATA_HTML_BYTES
        ));
    }

    let mut stream = response.bytes_stream();
    let mut body: Vec<u8> = Vec::new();
    let mut budget = ByteBudget::default();
    let read_body = async {
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| format!("Failed to read response body: {}", e))?;
            budget.add(chunk.len())?;
            body.extend_from_slice(&chunk);
        }
        Ok::<(), String>(())
    };
    #[cfg(target_arch = "wasm32")]
    {
        use futures::FutureExt;
        let read_fut = read_body.fuse();
        let deadline = nostrblue_platform::timer::sleep(std::time::Duration::from_secs(15)).fuse();
        futures::pin_mut!(read_fut, deadline);
        futures::select! {
            res = read_fut => res?,
            _ = deadline => return Err("Request timeout".to_string()),
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        read_body.await?;
    }
    // Lossy decode (as the previous whole-body `text()` read was): a stray
    // invalid byte must not fail extraction of the surrounding ASCII tags.
    Ok(String::from_utf8_lossy(&body).into_owned())
}
/// Parse HTML and extract metadata from meta tags
fn parse_html_metadata(html: &str, url: String) -> UrlMetadata {
    let mut metadata = UrlMetadata {
        url,
        ..Default::default()
    };
    if let Some(title) = extract_tag_content(html, "<title", "</title>") {
        metadata.title = Some(clean_text(&title));
    }
    let meta_tags = extract_meta_tags(html);
    if let Some(og_title) = meta_tags
        .iter()
        .find(|tag| tag.property.as_deref() == Some("og:title"))
        .and_then(|tag| tag.content.clone())
    {
        metadata.title = Some(clean_text(&og_title));
    } else if let Some(twitter_title) = meta_tags
        .iter()
        .find(|tag| tag.name.as_deref() == Some("twitter:title"))
        .and_then(|tag| tag.content.clone())
    {
        metadata.title = Some(clean_text(&twitter_title));
    }
    if let Some(og_desc) = meta_tags
        .iter()
        .find(|tag| tag.property.as_deref() == Some("og:description"))
        .and_then(|tag| tag.content.clone())
    {
        metadata.description = Some(clean_text(&og_desc));
    } else if let Some(twitter_desc) = meta_tags
        .iter()
        .find(|tag| tag.name.as_deref() == Some("twitter:description"))
        .and_then(|tag| tag.content.clone())
    {
        metadata.description = Some(clean_text(&twitter_desc));
    } else if let Some(desc) = meta_tags
        .iter()
        .find(|tag| tag.name.as_deref() == Some("description"))
        .and_then(|tag| tag.content.clone())
    {
        metadata.description = Some(clean_text(&desc));
    }
    let raw_image = meta_tags
        .iter()
        .find(|tag| tag.property.as_deref() == Some("og:image"))
        .and_then(|tag| tag.content.clone())
        .or_else(|| {
            meta_tags
                .iter()
                .find(|tag| tag.name.as_deref() == Some("twitter:image"))
                .and_then(|tag| tag.content.clone())
        });
    if let Some(raw_img) = raw_image {
        let trimmed = raw_img.trim();
        let resolved = url::Url::parse(&metadata.url)
            .ok()
            .and_then(|base| base.join(trimmed).ok())
            .map(|u| u.to_string())
            .unwrap_or_else(|| trimmed.to_string());
        if is_allowed_metadata_url(&resolved, nostrblue_platform::http::is_proxy_active()) {
            metadata.image = Some(resolved);
        } else {
            log::debug!("Dropped unsafe/non-public og:image URL");
        }
    }
    if let Some(site_name) = meta_tags
        .iter()
        .find(|tag| tag.property.as_deref() == Some("og:site_name"))
        .and_then(|tag| tag.content.clone())
    {
        metadata.site_name = Some(clean_text(&site_name));
    }
    metadata
}
/// Represents a meta tag
#[derive(Debug)]
struct MetaTag {
    name: Option<String>,
    property: Option<String>,
    content: Option<String>,
}
/// Find the closing '>' bracket while ignoring those inside quotes
fn find_unquoted_close_bracket(tag: &str) -> Option<usize> {
    let bytes = tag.as_bytes();
    let mut in_single_quote = false;
    let mut in_double_quote = false;
    for (i, &byte) in bytes.iter().enumerate() {
        match byte {
            b'\'' if !in_double_quote => in_single_quote = !in_single_quote,
            b'"' if !in_single_quote => in_double_quote = !in_double_quote,
            b'>' if !in_single_quote && !in_double_quote => return Some(i),
            _ => {}
        }
    }
    None
}
/// Extract all meta tags from HTML
fn extract_meta_tags(html: &str) -> Vec<MetaTag> {
    let mut tags = Vec::new();
    let mut pos = 0;
    while pos < html.len() {
        if let Some(lt_pos) = html[pos..].find('<') {
            let meta_pos = pos + lt_pos;
            let remaining = &html[meta_pos..];
            if remaining.len() >= 5
                && remaining
                    .get(..5)
                    .is_some_and(|s| s.eq_ignore_ascii_case("<meta"))
            {
                let close_offset = find_unquoted_close_bracket(remaining);
                if let Some(offset) = close_offset {
                    let tag_content = &remaining[..offset];
                    let name = extract_attribute(tag_content, "name");
                    let property = extract_attribute(tag_content, "property");
                    let content = extract_attribute(tag_content, "content");
                    if name.is_some() || property.is_some() {
                        tags.push(MetaTag {
                            name,
                            property,
                            content,
                        });
                    }
                    pos = meta_pos + offset + 1;
                } else {
                    break;
                }
            } else {
                pos = meta_pos + 1;
            }
        } else {
            break;
        }
    }
    tags
}
/// Extract attribute value from HTML tag
fn extract_attribute(tag: &str, attr_name: &str) -> Option<String> {
    let tag_lower = tag.to_ascii_lowercase();
    let attr_name_lower = attr_name.to_ascii_lowercase();
    let mut search_pos = 0;
    while let Some(attr_pos) = tag_lower[search_pos..].find(&attr_name_lower) {
        let actual_pos = search_pos + attr_pos;
        let is_word_start = actual_pos == 0
            || tag_lower.as_bytes()[actual_pos - 1].is_ascii_whitespace()
            || tag_lower.as_bytes()[actual_pos - 1] == b'<';
        if !is_word_start {
            search_pos = actual_pos + 1;
            continue;
        }
        let mut pos = actual_pos + attr_name_lower.len();
        while pos < tag.len() && tag.as_bytes()[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= tag.len() || tag.as_bytes()[pos] != b'=' {
            search_pos = actual_pos + 1;
            continue;
        }
        pos += 1;
        while pos < tag.len() && tag.as_bytes()[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= tag.len() {
            return None;
        }
        let remaining = &tag[pos..];
        if let Some(first_char) = remaining.chars().next() {
            if first_char == '"' || first_char == '\'' {
                if let Some(close_pos) = remaining[1..].find(first_char) {
                    return Some(remaining[1..close_pos + 1].to_string());
                }
            } else {
                let end_pos = remaining
                    .find(|c: char| c.is_ascii_whitespace() || c == '>')
                    .unwrap_or(remaining.len());
                return Some(remaining[..end_pos].to_string());
            }
        }
        return None;
    }
    None
}
/// Extract content between opening and closing tags
fn extract_tag_content(html: &str, open_tag: &str, close_tag: &str) -> Option<String> {
    let html_lower = html.to_ascii_lowercase();
    let open_tag_lower = open_tag.to_ascii_lowercase();
    let close_tag_lower = close_tag.to_ascii_lowercase();
    if let Some(start_pos) = html_lower.find(&open_tag_lower)
        && let Some(tag_end) = html_lower[start_pos..].find('>') {
            let content_start = start_pos + tag_end + 1;
            if let Some(close_pos) = html_lower[content_start..].find(&close_tag_lower) {
                let content = &html[content_start..content_start + close_pos];
                return Some(content.to_string());
            }
        }
    None
}
/// Clean text by decoding HTML entities and trimming whitespace
fn clean_text(text: &str) -> String {
    let mut result = text.trim().to_string();
    result = result.replace("&amp;", "&");
    result = result.replace("&lt;", "<");
    result = result.replace("&gt;", ">");
    result = result.replace("&quot;", "\"");
    result = result.replace("&#39;", "'");
    result = result.replace("&apos;", "'");
    result = result.replace("&nbsp;", " ");
    let mut decoded = String::new();
    let mut chars = result.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '&' && chars.peek() == Some(&'#') {
            let hash_ch = chars.next().unwrap();
            let (is_hex, hex_ch) = if chars.peek() == Some(&'x') || chars.peek() == Some(&'X') {
                (true, Some(chars.next().unwrap()))
            } else {
                (false, None)
            };
            let mut num_str = String::new();
            let mut has_semicolon = false;
            while let Some(&next_ch) = chars.peek() {
                if next_ch == ';' {
                    chars.next();
                    has_semicolon = true;
                    break;
                } else if next_ch.is_alphanumeric() {
                    num_str.push(next_ch);
                    chars.next();
                } else {
                    break;
                }
            }
            if !num_str.is_empty() {
                let code_point = if is_hex {
                    u32::from_str_radix(&num_str, 16).ok()
                } else {
                    num_str.parse::<u32>().ok()
                };
                if let Some(cp) = code_point
                    && let Some(decoded_char) = char::from_u32(cp) {
                        decoded.push(decoded_char);
                        continue;
                    }
            }
            decoded.push('&');
            decoded.push(hash_ch);
            if let Some(x_char) = hex_ch {
                decoded.push(x_char);
            }
            decoded.push_str(&num_str);
            if has_semicolon {
                decoded.push(';');
            }
        } else {
            decoded.push(ch);
        }
    }
    result = decoded;
    result = result.split_whitespace().collect::<Vec<_>>().join(" ");
    result
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn test_extract_attribute() {
        let tag = r#"<meta property="og:title" content="Test Title">"#;
        assert_eq!(
            extract_attribute(tag, "property"),
            Some("og:title".to_string())
        );
        assert_eq!(
            extract_attribute(tag, "content"),
            Some("Test Title".to_string())
        );
    }
    #[test]
    fn test_extract_tag_content() {
        let html = r#"<title>Page Title</title>"#;
        assert_eq!(
            extract_tag_content(html, "<title", "</title>"),
            Some("Page Title".to_string()),
        );
    }
    #[test]
    fn test_clean_text() {
        assert_eq!(clean_text("  Hello &amp; World  "), "Hello & World");
        assert_eq!(clean_text("Test&nbsp;&nbsp;Text"), "Test Text");
    }
    #[test]
    fn test_parse_html_metadata() {
        let html = r#"
            <html>
            <head>
                <title>Test Page</title>
                <meta property="og:title" content="OG Title">
                <meta property="og:description" content="OG Description">
                <meta property="og:image" content="https://example.com/image.jpg">
                <meta property="og:site_name" content="Example Site">
            </head>
            </html>
        "#;
        let metadata = parse_html_metadata(html, "https://example.com".to_string());
        assert_eq!(metadata.title, Some("OG Title".to_string()));
        assert_eq!(metadata.description, Some("OG Description".to_string()));
        assert_eq!(
            metadata.image,
            Some("https://example.com/image.jpg".to_string())
        );
        assert_eq!(metadata.site_name, Some("Example Site".to_string()));
    }

    #[test]
    fn declared_length_is_capped() {
        // No header (chunked transfer): the running budget bounds the read.
        assert!(declared_length_acceptable(None));
        assert!(declared_length_acceptable(Some(0)));
        assert!(declared_length_acceptable(Some(
            MAX_METADATA_HTML_BYTES as u64
        )));
        assert!(!declared_length_acceptable(Some(
            MAX_METADATA_HTML_BYTES as u64 + 1
        )));
        assert!(!declared_length_acceptable(Some(u64::MAX)));
    }

    #[test]
    fn byte_budget_counter_stops_at_the_cap() {
        let mut budget = ByteBudget::default();
        let chunk = 100_000usize;
        let mut last_ok = 0usize;
        let mut pushes = 0usize;
        loop {
            match budget.add(chunk) {
                Ok(total) => {
                    assert!(total <= MAX_METADATA_HTML_BYTES);
                    last_ok = total;
                }
                Err(e) => {
                    assert!(e.contains("metadata limit"), "{e}");
                    break;
                }
            }
            pushes += 1;
            assert!(pushes < 100, "budget must be exhaustible");
        }
        // Ten full chunks fit (1_000_000); the eleventh (1_100_000) would
        // cross the 1 MiB cap and is refused.
        assert_eq!(last_ok, 1_000_000);
        assert_eq!(pushes, 10);
        // The counter is pinned at the cap and never moves past it, however
        // many more chunks arrive — including one that would overflow.
        assert_eq!(budget.received, MAX_METADATA_HTML_BYTES);
        assert!(budget.add(1).is_err());
        assert!(budget.add(usize::MAX).is_err());
        assert_eq!(budget.received, MAX_METADATA_HTML_BYTES);
    }

    #[test]
    fn byte_budget_accepts_exactly_the_cap_then_refuses() {
        let mut budget = ByteBudget::default();
        assert_eq!(budget.add(MAX_METADATA_HTML_BYTES), Ok(MAX_METADATA_HTML_BYTES));
        assert!(budget.add(1).is_err());
        assert_eq!(budget.received, MAX_METADATA_HTML_BYTES);
        // Zero-length chunks are a no-op.
        let mut budget = ByteBudget::default();
        assert_eq!(budget.add(0), Ok(0));
        assert_eq!(budget.received, 0);
    }

    #[test]
    fn metadata_target_refuses_private_and_plaintext_hosts() {
        // Plain host names and http:// input are upgraded and must still
        // land on a public https host.
        assert_eq!(
            metadata_target_url("example.com/page"),
            Ok("https://example.com/page".to_string())
        );
        assert_eq!(
            metadata_target_url("http://example.com/a?b=1"),
            Ok("https://example.com/a?b=1".to_string())
        );
        // Anything that resolves to the user's own network is refused.
        for url in [
            "http://127.0.0.1:8080/admin",
            "http://192.168.1.1/router",
            "http://10.0.0.1/",
            "http://169.254.169.254/latest/meta-data",
            "http://localhost:3000/",
            "localhost",
            "http://[::1]/",
            "http://172.16.0.1/",
            "http://100.64.0.1/",
        ] {
            let err = metadata_target_url(url).expect_err(url);
            assert!(err.contains("non-public"), "{url}: {err}");
        }
        // Embedded credentials, non-http schemes, and unproxied .onion hosts never pass.
        assert!(metadata_target_url("https://user:pw@example.com/").is_err());
        assert!(metadata_target_url("javascript:alert(1)").is_err());
        assert!(metadata_target_url("").is_err());
        assert!(metadata_target_url_with_proxy("https://example123456.onion/page", false).is_err());
        assert!(metadata_target_url_with_proxy("http://example123456.onion/page", false).is_err());
        assert_eq!(
            metadata_target_url_with_proxy("https://example123456.onion/page", true),
            Ok("https://example123456.onion/page".to_string())
        );
    }

    #[test]
    fn clear_url_metadata_cache_removes_all_entries() {
        let url = "https://example.com/clear-cache-test";
        cache_url_metadata(
            url,
            &UrlMetadata {
                title: Some("Cached".to_string()),
                url: url.to_string(),
                ..Default::default()
            },
        );
        assert!(get_cached_url_metadata(url).is_some());
        clear_url_metadata_cache();
        assert!(get_cached_url_metadata(url).is_none());
    }
}
