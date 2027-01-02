//! Implements a Blossom client for interacting with Blossom servers

use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use bitcoin_hashes::sha256::Hash as Sha256Hash;
// nostr.blue: upload bodies are refcount-shared (`Bytes`) so the
// /media -> /upload -> 402-retry chain holds ONE byte buffer across all
// attempts instead of one full clone per attempt (reqwest's `Body`
// takes `Bytes` zero-copy on both the wasm and native backends).
use bytes::Bytes;
use nostr::prelude::*;
use nostr::types::Url;
#[cfg(not(target_arch = "wasm32"))]
use reqwest::header::{COOKIE, HeaderName, LOCATION, PROXY_AUTHORIZATION};
use reqwest::header::{
    ACCEPT_RANGES, ALLOW, AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, HeaderValue,
    RANGE,
};
#[cfg(not(target_arch = "wasm32"))]
use reqwest::redirect::Policy;
#[cfg(not(target_arch = "wasm32"))]
use reqwest::Response;
use reqwest::{ClientBuilder, Method, StatusCode};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::bud01::{BlossomAuthorization, BlossomAuthorizationScope, BlossomAuthorizationVerb};
use crate::bud02::BlobDescriptor;
use crate::bud03::extract_sha256;
use crate::bud10::BlossomUri;
use crate::error::{Error, ErrorKind};

/// Per-request timeout for lightweight OPTIONS/HEAD capability probes.
pub const BLOB_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
// nostr.blue: syntactically valid placeholder sha256 used for BUD-01 OPTIONS /<sha256> discovery.
#[cfg(not(target_arch = "wasm32"))]
const OPTIONS_PROBE_SHA256: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

// nostr.blue: hard ceiling for any single blob fetch (BUD-10 resolution and
// GET /<sha256>). Guards against servers that omit or lie about
// Content-Length; the streaming reader below also aborts the moment this cap
// (or a tighter expected-size cap) is exceeded.
const BLOB_FETCH_HARD_CAP: u64 = 64 * 1024 * 1024;
// nostr.blue: 64 KiB cap on upload, mirror, and media descriptor JSON responses
// (ported from upstream commit 2e367417).
const MAX_DESCRIPTOR_BYTES: usize = 64 * 1024;
// nostr.blue: 4 MiB cap on BUD-02/BUD-12 GET /list/<pubkey> JSON pages.
const MAX_LIST_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;
/// Maximum hops for bounded same-hash BUD-01 CDN redirects.
pub const MAX_BLOB_REDIRECTS: usize = 5;

/// Per-request timeout for blob fetches (works on both native and wasm32).
pub const BLOB_FETCH_TIMEOUT: Duration = Duration::from_secs(30);

// nostr.blue: effective byte cap for one fetch — the expected size when one
// is known (BUD-10 `sz`), clamped to the hard cap; the hard cap otherwise.
fn effective_fetch_cap(expected_size: Option<u64>, hard_cap: u64) -> u64 {
    expected_size.map_or(hard_cap, |size| size.min(hard_cap))
}

// nostr.blue: running-cap decision — would appending `chunk_len` bytes to an
// already-`received` buffer exceed `cap`? Pure so the abort semantics are
// unit-testable without a network.
fn chunk_exceeds_cap(received: usize, chunk_len: usize, cap: u64) -> bool {
    received.saturating_add(chunk_len) as u64 > cap
}

// nostr.blue: reported Content-Length, when the server sends a readable one
// (it is a CORS-safelisted response header, so this works cross-origin too).
fn headers_content_length(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse().ok())
}

// nostr.blue: shared bounded same-hash redirect follower for native BUD-01
// redirecting CDNs across `get_blob_with_payment_or_402`, `head_blob_metadata`,
// `resolve_uri`, `head_probe`, and `download_blob_checked`.
/// Returns `true` for HTTP redirect statuses followed by bounded same-hash blob fetches.
#[cfg(not(target_arch = "wasm32"))]
pub fn is_followable_blob_redirect(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    )
}

/// Strips authorization, cookie, and custom `x-*` headers before cross-origin redirects.
#[cfg(not(target_arch = "wasm32"))]
pub fn strip_sensitive_headers_for_cross_origin(headers: &mut HeaderMap) {
    headers.remove(AUTHORIZATION);
    headers.remove(COOKIE);
    headers.remove(PROXY_AUTHORIZATION);
    let x_headers: Vec<HeaderName> = headers
        .keys()
        .filter(|name| name.as_str().starts_with("x-"))
        .cloned()
        .collect();
    for name in x_headers {
        headers.remove(&name);
    }
}

/// Validates a same-hash redirect target, optionally permitting `.onion` hosts when Tor is active.
#[cfg(not(target_arch = "wasm32"))]
pub fn validate_same_hash_redirect_target_with_onion(
    initial_url: &Url,
    current_url: &Url,
    location: &str,
    expected_sha256: Sha256Hash,
    base_is_public: bool,
    allow_onion: bool,
) -> Result<Url, Error> {
    if location.bytes().any(|b| b.is_ascii_control()) {
        return Err(Error::with_static_message(
            ErrorKind::Invalid,
            "Redirect 'Location' header contains control characters",
        ));
    }
    let next_url = current_url.join(location.trim())?;
    if !matches!(next_url.scheme(), "http" | "https")
        || next_url.host().is_none()
        || !next_url.username().is_empty()
        || next_url.password().is_some()
    {
        return Err(Error::with_static_message(
            ErrorKind::Invalid,
            "Redirect target has disallowed scheme or embedded credentials",
        ));
    }
    if (initial_url.scheme() == "https" || current_url.scheme() == "https")
        && next_url.scheme() != "https"
    {
        return Err(Error::with_static_message(
            ErrorKind::Invalid,
            "Redirect downgraded from HTTPS to insecure scheme",
        ));
    }
    if BlossomClient::is_onion_host(&next_url) && !allow_onion {
        return Err(Error::with_static_message(
            ErrorKind::Invalid,
            "Redirect targeted an unproxied .onion host",
        ));
    }
    if !BlossomClient::is_public_blossom_host_with_onion(&next_url, allow_onion)
        && (base_is_public || next_url.origin() != initial_url.origin())
    {
        return Err(Error::with_static_message(
            ErrorKind::Invalid,
            "Redirect targeted a private or local host",
        ));
    }
    if extract_sha256(next_url.path()) != Some(expected_sha256) {
        return Err(Error::with_static_message(
            ErrorKind::Invalid,
            "Redirect path does not preserve blob SHA256",
        ));
    }
    Ok(next_url)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
fn validate_same_hash_redirect_target(
    initial_url: &Url,
    current_url: &Url,
    location: &str,
    expected_sha256: Sha256Hash,
    base_is_public: bool,
) -> Result<Url, Error> {
    validate_same_hash_redirect_target_with_onion(
        initial_url,
        current_url,
        location,
        expected_sha256,
        base_is_public,
        false,
    )
}

#[cfg(not(target_arch = "wasm32"))]
async fn follow_same_hash_redirects_from_response(
    client: &reqwest::Client,
    method: Method,
    initial_url: &Url,
    mut response: Response,
    mut headers: HeaderMap,
    expected_sha256: Sha256Hash,
    timeout: Option<Duration>,
    allow_onion: bool,
) -> Result<Response, Error> {
    let mut trusted_origin = Some(initial_url.origin());
    let base_is_public = BlossomClient::is_public_blossom_host_with_onion(initial_url, allow_onion);

    for _ in 0..MAX_BLOB_REDIRECTS {
        if !is_followable_blob_redirect(response.status()) {
            break;
        }
        let location = response.headers().get(LOCATION).ok_or_else(|| {
            Error::with_static_message(
                ErrorKind::Invalid,
                "Redirect response missing 'Location' header",
            )
        })?;
        let next_url = validate_same_hash_redirect_target_with_onion(
            initial_url,
            response.url(),
            location.to_str()?,
            expected_sha256,
            base_is_public,
            allow_onion,
        )?;
        let is_trusted = trusted_origin.as_ref() == Some(&next_url.origin());
        if !is_trusted {
            strip_sensitive_headers_for_cross_origin(&mut headers);
            trusted_origin = None;
        }
        let mut req = client.request(method.clone(), next_url).headers(headers.clone());
        if let Some(dur) = timeout {
            req = req.timeout(dur);
        }
        response = req.send().await?;
    }

    if is_followable_blob_redirect(response.status()) {
        return Err(Error::with_static_message(
            ErrorKind::Invalid,
            "Too many blob redirects",
        ));
    }
    Ok(response)
}

/// Sends a native Blossom `GET` or `HEAD` request while following up to
/// [`MAX_BLOB_REDIRECTS`] bounded, SSRF-validated, same-SHA256 redirects
/// (BUD-01 CDN `307`/`308` plus `301`/`302`), permanently stripping
/// `Authorization`, `Cookie`, `Proxy-Authorization`, and all `X-*` headers
/// once a redirect leaves the initial origin.
#[cfg(not(target_arch = "wasm32"))]
pub async fn send_following_same_hash_redirects(
    client: &reqwest::Client,
    method: Method,
    initial_url: Url,
    headers: HeaderMap,
    expected_sha256: Sha256Hash,
    timeout: Option<Duration>,
) -> Result<Response, Error> {
    send_following_same_hash_redirects_with_onion(
        client,
        method,
        initial_url,
        headers,
        expected_sha256,
        timeout,
        false,
    )
    .await
}

/// Sends an HTTP request following bounded same-hash redirects with optional `.onion` support.
#[cfg(not(target_arch = "wasm32"))]
pub async fn send_following_same_hash_redirects_with_onion(
    client: &reqwest::Client,
    method: Method,
    initial_url: Url,
    headers: HeaderMap,
    expected_sha256: Sha256Hash,
    timeout: Option<Duration>,
    allow_onion: bool,
) -> Result<Response, Error> {
    let mut req = client
        .request(method.clone(), initial_url.clone())
        .headers(headers.clone());
    if let Some(dur) = timeout {
        req = req.timeout(dur);
    }
    let response = req.send().await?;
    follow_same_hash_redirects_from_response(
        client,
        method,
        &initial_url,
        response,
        headers,
        expected_sha256,
        timeout,
        allow_onion,
    )
    .await
}

// nostr.blue: unified HTTP response wrapper. On native builds it wraps
// `reqwest::Response` directly (whose `ClientBuilder::redirect(Policy::none())`
// already disables automatic redirects). On `wasm32`, `reqwest`'s Fetch
// backend has no redirect control and defaults to `redirect: "follow"`, which
// would silently forward `X-Cashu`, `X-Lightning`, and `Authorization` bearer
// headers across 3xx redirects. On `wasm32` this wrapper uses `web_sys` Fetch
// with `RequestRedirect::Manual` and rejects 3xx / `opaqueredirect` responses.
#[cfg(not(target_arch = "wasm32"))]
struct BlossomHttpResponse(Response);

#[cfg(not(target_arch = "wasm32"))]
impl BlossomHttpResponse {
    fn status(&self) -> StatusCode {
        self.0.status()
    }

    fn headers(&self) -> &HeaderMap {
        self.0.headers()
    }

    fn url(&self) -> &Url {
        self.0.url()
    }

    fn content_length(&self) -> Option<u64> {
        headers_content_length(self.0.headers()).or_else(|| self.0.content_length())
    }

    fn into_error(self, prefix: &'static str) -> Error {
        Error::response(prefix, self.0)
    }

    async fn read_body_capped(self, cap: u64) -> Result<Vec<u8>, Error> {
        BlossomClient::read_body_capped(self.0, cap).await
    }

    async fn read_descriptor_bounded(self) -> Result<BlobDescriptor, Error> {
        read_descriptor_bounded(self.0).await
    }

    async fn json<D: DeserializeOwned>(self, cap: u64) -> Result<D, Error> {
        let body = self.read_body_capped(cap).await?;
        serde_json::from_slice(&body)
            .map_err(|error| Error::new(ErrorKind::Http, error.to_string()))
    }
}

#[cfg(not(target_arch = "wasm32"))]
async fn read_descriptor_bounded(response: Response) -> Result<BlobDescriptor, Error> {
    use futures_util::StreamExt;
    use std::pin::pin;

    let too_large = || {
        Error::new(
            ErrorKind::Invalid,
            "Blob descriptor exceeds the 64 KiB response limit",
        )
    };
    if headers_content_length(response.headers())
        .or_else(|| response.content_length())
        .is_some_and(|size| size > MAX_DESCRIPTOR_BYTES as u64)
    {
        return Err(too_large());
    }
    let mut body = Vec::new();
    let mut chunks = pin!(response.bytes_stream());
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk?;
        if chunk.len() > MAX_DESCRIPTOR_BYTES - body.len() {
            return Err(too_large());
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body)
        .map_err(|error| Error::new(ErrorKind::Http, error.to_string()))
}

#[cfg(target_arch = "wasm32")]
mod web_manual_fetch {
    use super::*;
    use js_sys::{Array, Function, Promise, Reflect, Uint8Array};
    use reqwest::header::HeaderName;
    use wasm_bindgen::closure::Closure;
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::JsFuture;

    #[wasm_bindgen]
    extern "C" {
        #[wasm_bindgen(js_name = fetch)]
        fn js_fetch(input: &web_sys::Request) -> Promise;

        #[wasm_bindgen(js_name = setTimeout)]
        fn js_set_timeout(handler: &Function, timeout_ms: i32) -> JsValue;

        #[wasm_bindgen(js_name = clearTimeout)]
        fn js_clear_timeout(handle: JsValue);
    }

    fn js_err(prefix: &str, err: JsValue) -> Error {
        let detail = err
            .as_string()
            .unwrap_or_else(|| format!("{err:?}"));
        Error::new(ErrorKind::Http, format!("{prefix}: {detail}"))
    }

    pub(super) struct WebAbortGuard {
        ctrl: web_sys::AbortController,
        timeout: Option<(JsValue, Closure<dyn FnMut()>)>,
    }

    impl WebAbortGuard {
        fn new() -> Result<Self, Error> {
            let ctrl = web_sys::AbortController::new()
                .map_err(|e| js_err("Failed to create AbortController", e))?;
            Ok(Self {
                ctrl,
                timeout: None,
            })
        }

        fn signal(&self) -> web_sys::AbortSignal {
            self.ctrl.signal()
        }

        fn set_timeout(&mut self, duration: Duration) {
            let ctrl = self.ctrl.clone();
            let cb: Closure<dyn FnMut()> = Closure::once(move || {
                ctrl.abort_with_reason(&JsValue::from_str("Blossom request timed out"));
            });
            let millis = i32::try_from(duration.as_millis()).unwrap_or(i32::MAX);
            let handle = js_set_timeout(cb.as_ref().unchecked_ref::<Function>(), millis);
            if let Some((old_handle, _)) = self.timeout.replace((handle, cb)) {
                js_clear_timeout(old_handle);
            }
        }
    }

    impl Drop for WebAbortGuard {
        fn drop(&mut self) {
            self.ctrl.abort();
            if let Some((handle, _)) = self.timeout.take() {
                js_clear_timeout(handle);
            }
        }
    }

    pub(super) struct BlossomHttpResponse {
        status: StatusCode,
        headers: HeaderMap,
        url: Url,
        raw: web_sys::Response,
        _abort: WebAbortGuard,
    }

    impl BlossomHttpResponse {
        pub(super) fn status(&self) -> StatusCode {
            self.status
        }

        pub(super) fn headers(&self) -> &HeaderMap {
            &self.headers
        }

        pub(super) fn url(&self) -> &Url {
            &self.url
        }

        pub(super) fn content_length(&self) -> Option<u64> {
            headers_content_length(&self.headers)
        }

        pub(super) fn into_error(self, prefix: &'static str) -> Error {
            let reason = self
                .headers
                .get("x-reason")
                .and_then(|h| h.to_str().ok())
                .unwrap_or("No reason provided");
            Error::new(ErrorKind::Http, format!("{prefix}: {} - {reason}", self.status))
        }

        pub(super) async fn read_body_capped(self, cap: u64) -> Result<Vec<u8>, Error> {
            if self.content_length().is_some_and(|len| len > cap) {
                return Err(BlossomClient::cap_exceeded_error(cap));
            }
            if let Some(stream) = self.raw.body() {
                let reader: web_sys::ReadableStreamDefaultReader = stream
                    .get_reader()
                    .dyn_into()
                    .map_err(|e| js_err("Failed to acquire response stream reader", e.into()))?;
                let mut data = Vec::new();
                let done_key = JsValue::from_str("done");
                let value_key = JsValue::from_str("value");
                loop {
                    let next = JsFuture::from(reader.read())
                        .await
                        .map_err(|e| js_err("Failed reading Blossom response stream", e))?;
                    let done = Reflect::get(&next, &done_key)
                        .ok()
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    if done {
                        break;
                    }
                    let value = Reflect::get(&next, &value_key)
                        .map_err(|e| js_err("Missing response stream chunk value", e))?;
                    if value.is_null() || value.is_undefined() {
                        continue;
                    }
                    let arr = Uint8Array::new(&value);
                    let chunk_len = arr.byte_length() as usize;
                    if chunk_exceeds_cap(data.len(), chunk_len, cap) {
                        let _ = JsFuture::from(reader.cancel()).await;
                        return Err(BlossomClient::cap_exceeded_error(cap));
                    }
                    let start = data.len();
                    data.resize(start + chunk_len, 0);
                    arr.copy_to(&mut data[start..]);
                }
                return Ok(data);
            }

            let promise = self
                .raw
                .array_buffer()
                .map_err(|e| js_err("Failed reading Blossom response body", e))?;
            let buf = JsFuture::from(promise)
                .await
                .map_err(|e| js_err("Failed awaiting Blossom response body", e))?;
            let arr = Uint8Array::new(&buf);
            if u64::from(arr.byte_length()) > cap {
                return Err(BlossomClient::cap_exceeded_error(cap));
            }
            Ok(arr.to_vec())
        }

        pub(super) async fn read_descriptor_bounded(self) -> Result<BlobDescriptor, Error> {
            let too_large = || {
                Error::new(
                    ErrorKind::Invalid,
                    "Blob descriptor exceeds the 64 KiB response limit",
                )
            };
            if self
                .content_length()
                .is_some_and(|size| size > MAX_DESCRIPTOR_BYTES as u64)
            {
                return Err(too_large());
            }
            let body = self
                .read_body_capped(MAX_DESCRIPTOR_BYTES as u64)
                .await
                .map_err(|e| {
                    if e.kind() == ErrorKind::Invalid {
                        too_large()
                    } else {
                        e
                    }
                })?;
            serde_json::from_slice(&body)
                .map_err(|error| Error::new(ErrorKind::Http, error.to_string()))
        }

        pub(super) async fn json<D: DeserializeOwned>(self, cap: u64) -> Result<D, Error> {
            let body = self.read_body_capped(cap).await?;
            serde_json::from_slice(&body)
                .map_err(|error| Error::new(ErrorKind::Http, error.to_string()))
        }
    }

    pub(super) async fn send(
        method: Method,
        url: Url,
        headers: &HeaderMap,
        body: Option<Bytes>,
        timeout: Option<Duration>,
    ) -> Result<BlossomHttpResponse, Error> {
        let init = web_sys::RequestInit::new();
        init.set_method(method.as_str());
        init.set_mode(web_sys::RequestMode::Cors);
        // CRITICAL (BUD-07 / BUD-11): never allow the browser Fetch engine to
        // follow 3xx redirects automatically while carrying `X-Cashu`,
        // `X-Lightning`, or `Authorization` headers.
        init.set_redirect(web_sys::RequestRedirect::Manual);

        let js_headers = web_sys::Headers::new()
            .map_err(|e| js_err("Failed to create Fetch Headers", e))?;
        for (name, value) in headers {
            // `Content-Length` is a forbidden Fetch request header set by the
            // browser automatically from the request body.
            if name == CONTENT_LENGTH {
                continue;
            }
            let value_str = value.to_str()?;
            js_headers
                .append(name.as_str(), value_str)
                .map_err(|e| js_err("Failed to append Fetch header", e))?;
        }
        init.set_headers_headers(&js_headers);

        if let Some(body_bytes) = body {
            if !body_bytes.is_empty() {
                let arr = Uint8Array::from(body_bytes.as_ref());
                init.set_body(&arr.into());
            }
        }

        let mut abort = WebAbortGuard::new()?;
        if let Some(dur) = timeout {
            abort.set_timeout(dur);
        }
        init.set_signal(Some(&abort.signal()));

        let js_req = web_sys::Request::new_with_str_and_init(url.as_str(), &init)
            .map_err(|e| js_err("Failed to build Fetch Request", e))?;

        let raw_val = JsFuture::from(js_fetch(&js_req))
            .await
            .map_err(|e| js_err("Blossom fetch failed", e))?;
        let raw_resp: web_sys::Response = raw_val
            .dyn_into()
            .map_err(|e| js_err("Blossom fetch returned non-Response value", e))?;

        let resp_type = raw_resp.type_();
        let raw_status = raw_resp.status();
        if resp_type == web_sys::ResponseType::Opaqueredirect || (300..400).contains(&raw_status) {
            return Err(Error::with_static_message(
                ErrorKind::Invalid,
                "Refused HTTP redirect on Blossom request to protect bearer payment/auth headers",
            ));
        }
        if resp_type == web_sys::ResponseType::Error
            || resp_type == web_sys::ResponseType::Opaque
            || raw_status == 0
        {
            return Err(Error::with_static_message(
                ErrorKind::Http,
                "Blossom fetch returned an opaque or network-error response",
            ));
        }

        let status = StatusCode::from_u16(raw_status).map_err(|_| {
            Error::new(
                ErrorKind::Http,
                format!("Invalid HTTP status code from Blossom server: {raw_status}"),
            )
        })?;

        let mut resp_headers = HeaderMap::new();
        let raw_headers = raw_resp.headers();
        if let Ok(Some(iter)) = js_sys::try_iter(&raw_headers) {
            for item in iter.flatten() {
                let pair = Array::from(&item);
                if let (Some(k), Some(v)) = (pair.get(0).as_string(), pair.get(1).as_string()) {
                    if let (Ok(name), Ok(val)) = (
                        HeaderName::from_bytes(k.as_bytes()),
                        HeaderValue::from_str(&v),
                    ) {
                        resp_headers.append(name, val);
                    }
                }
            }
        }

        let final_url = Url::parse(&raw_resp.url()).unwrap_or(url);
        Ok(BlossomHttpResponse {
            status,
            headers: resp_headers,
            url: final_url,
            raw: raw_resp,
            _abort: abort,
        })
    }
}

#[cfg(target_arch = "wasm32")]
use web_manual_fetch::BlossomHttpResponse;

// nostr.blue: expose zero-redirect bounded Web Fetch for reactive BUD-11
// `t=get` read-auth in `blossom_uri.rs` so browsers never silently follow 3xx
// redirects while carrying signed `Authorization: Nostr` tokens.
/// Executes a `wasm32` Fetch request with `RequestRedirect::Manual`, rejecting
/// 3xx / `opaqueredirect` responses and bounding the response body to `max_bytes`.
#[cfg(target_arch = "wasm32")]
pub async fn fetch_no_redirect_bounded(
    method: Method,
    url: Url,
    headers: HeaderMap,
    timeout: Option<Duration>,
    max_bytes: u64,
) -> Result<(StatusCode, HeaderMap, Vec<u8>), Error> {
    let resp = web_manual_fetch::send(method, url, &headers, None, timeout).await?;
    let status = resp.status();
    let resp_headers = resp.headers().clone();
    let body = if max_bytes == 0 {
        Vec::new()
    } else {
        resp.read_body_capped(max_bytes).await?
    };
    Ok((status, resp_headers, body))
}

/// Outcome of a Blossom upload request that may surface an inline BUD-07 `402 Payment Required` challenge.
#[derive(Debug, Clone)]
pub enum BlossomUploadOutcome {
    /// Upload succeeded and returned a verified [`BlobDescriptor`].
    Uploaded(BlobDescriptor),
    /// Server responded with `402 Payment Required` and parsed BUD-07 payment requests.
    PaymentRequired(Vec<BlossomPaymentRequest>),
}

// nostr.blue: generic BUD-07 402 outcome shared across upload, media, mirror,
// download, delete, and list endpoints.
/// Outcome of any Blossom request that may surface an inline BUD-07 `402 Payment Required` challenge.
#[derive(Debug, Clone)]
pub enum BlossomTransferOutcome<T> {
    /// Operation succeeded.
    Ok(T),
    /// Server responded with `402 Payment Required` and parsed BUD-07 payment requests.
    PaymentRequired(Vec<BlossomPaymentRequest>),
}

// nostr.blue: BUD-01 OPTIONS feature discovery capability summary.
/// Discovered endpoint capabilities for a Blossom server via BUD-01 `OPTIONS`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BlossomServerCapabilities {
    /// Whether the server answered at least one probe request.
    pub reachable: bool,
    /// True when real BUD-01 `OPTIONS` capability discovery completed (native targets).
    /// On Web WASM, `OPTIONS` requests are skipped to avoid browser CORS preflight
    /// failures, so callers must not treat `false` capability flags as unsupported.
    pub probed_options: bool,
    /// `GET /<sha256>` (BUD-01)
    pub get: bool,
    /// `HEAD /<sha256>` (BUD-01)
    pub head: bool,
    /// `PUT /<sha256>` path-based upload (BUD-13)
    pub bud13_put_hash: bool,
    /// `POST /<sha256>` multi-source mirroring (BUD-13)
    pub bud13_post_mirror: bool,
    /// `DELETE /<sha256>` deletion (BUD-12)
    pub delete: bool,
    /// `PUT /upload` legacy upload (BUD-02)
    pub bud02_put_upload: bool,
    /// `HEAD /upload` upload preflight (BUD-06)
    pub bud06_head_upload: bool,
    /// `PUT /media` server-side optimization (BUD-05)
    pub bud05_put_media: bool,
    /// `HEAD /media` optimization preflight (BUD-05)
    pub bud05_head_media: bool,
    /// `PUT /mirror` legacy mirroring (BUD-04)
    pub bud04_put_mirror: bool,
    /// `PUT /report` blob reporting (BUD-09)
    pub bud09_put_report: bool,
    /// `GET /list/<pubkey>` blob listing (BUD-12)
    pub bud12_list: bool,
}

// nostr.blue: BUD-01 HEAD /<sha256> metadata including advisory RFC 8594 Sunset and BUD-07 402.
/// Metadata returned by `HEAD /<sha256>`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BlobHeadInfo {
    /// Whether the blob exists (`200 OK`).
    pub exists: bool,
    /// Advertised `Content-Length`, if present and numeric.
    pub content_length: Option<u64>,
    /// Advertised `Content-Type`, if present.
    pub content_type: Option<String>,
    /// Whether the server advertises `Accept-Ranges: bytes`.
    pub accept_ranges: bool,
    /// Optional advisory RFC 8594 `Sunset` HTTP-date header (BUD-01).
    pub sunset: Option<String>,
    /// Optional BUD-07 payment requests when `HEAD /<sha256>` returned `402 Payment Required`.
    pub payment_required: Option<Vec<BlossomPaymentRequest>>,
    /// Optional human-readable `X-Reason` header.
    pub reason: Option<String>,
}

// nostr.blue: BUD-01 OPTIONS method-list parser. When both `Allow` and
// `Access-Control-Allow-Methods` are present, requires a method to appear in
// BOTH lists (per BUD-01). When only one list is visible (e.g. WASM CORS
// where a server omitted `Access-Control-Expose-Headers: Allow` or a non-CORS
// server), falls back to the visible list.
/// Parses advertised HTTP methods from a BUD-01 `OPTIONS` response.
pub fn parse_options_methods(headers: &HeaderMap) -> Vec<String> {
    let parse_list = |name: &str| -> Option<Vec<String>> {
        let mut out = Vec::new();
        let mut saw_any = false;
        for val in headers.get_all(name) {
            saw_any = true;
            if let Ok(s) = val.to_str() {
                for item in s.split(',') {
                    let trimmed = item.trim().to_ascii_uppercase();
                    if !trimmed.is_empty() && !out.contains(&trimmed) {
                        out.push(trimmed);
                    }
                }
            }
        }
        saw_any.then_some(out)
    };

    let allow = parse_list(ALLOW.as_str());
    let cors = parse_list("access-control-allow-methods");
    match (allow, cors) {
        (Some(a), Some(c)) => a.into_iter().filter(|m| c.contains(m)).collect(),
        (Some(a), None) => a,
        (None, Some(c)) => c,
        (None, None) => Vec::new(),
    }
}

/// Builder for [`BlossomClient`] (ported from upstream `2f1cc3c9`).
#[derive(Debug)]
pub struct BlossomClientBuilder {
    base_url: Url,
    http_client_builder: Option<ClientBuilder>,
}

impl BlossomClientBuilder {
    /// Construct a new client builder.
    pub fn new(base_url: Url) -> Self {
        Self {
            base_url,
            http_client_builder: None,
        }
    }

    /// Set a custom `reqwest` [`ClientBuilder`].
    #[inline]
    pub fn http_client_builder(mut self, builder: ClientBuilder) -> Self {
        self.http_client_builder = Some(builder);
        self
    }

    /// Build the [`BlossomClient`].
    #[inline]
    pub fn build(self) -> Result<BlossomClient, Error> {
        BlossomClient::from_builder(self)
    }
}

/// A client for interacting with a Blossom server
///
/// <https://github.com/hzrd149/blossom>
#[derive(Debug, Clone)]
pub struct BlossomClient {
    base_url: Url,
    client: reqwest::Client,
    // nostr.blue: allow `.onion` descriptor/mirror/redirect hosts ONLY when
    // the caller has an active native SOCKS5h/Tor proxy.
    allow_onion: bool,
}

impl BlossomClient {
    /// Creates a new `BlossomClient` with the given base URL.
    pub fn new(mut base_url: Url) -> Self {
        base_url.set_path("/");
        base_url.set_query(None);
        base_url.set_fragment(None);
        Self {
            base_url,
            client: Self::build_client().unwrap(),
            allow_onion: false,
        }
    }

    /// Creates a new [`BlossomClientBuilder`].
    #[inline]
    pub fn builder(base_url: Url) -> BlossomClientBuilder {
        BlossomClientBuilder::new(base_url)
    }

    fn from_builder(builder: BlossomClientBuilder) -> Result<Self, Error> {
        let mut base_url = builder.base_url;
        base_url.set_path("/");
        base_url.set_query(None);
        base_url.set_fragment(None);
        let client_builder = builder.http_client_builder.unwrap_or_default();
        #[cfg(not(target_arch = "wasm32"))]
        let client_builder = client_builder.redirect(Policy::none());
        Ok(Self {
            base_url,
            client: client_builder.build()?,
            allow_onion: false,
        })
    }

    /// Creates a new `BlossomClient` using a caller-supplied `reqwest::Client`
    /// (e.g. a SOCKS5/Tor proxied client on native builds).
    pub fn with_client(mut base_url: Url, client: reqwest::Client) -> Self {
        base_url.set_path("/");
        base_url.set_query(None);
        base_url.set_fragment(None);
        Self {
            base_url,
            client,
            allow_onion: false,
        }
    }

    // nostr.blue: explicitly opt into `.onion` host validation when a native
    // SOCKS5h/Tor proxy is active.
    /// Configures whether `.onion` hosts are permitted for this client.
    pub fn with_allow_onion(mut self, allow_onion: bool) -> Self {
        self.allow_onion = allow_onion;
        self
    }

    /// Returns the normalized base URL of this Blossom server.
    pub fn base_url(&self) -> &Url {
        &self.base_url
    }

    // nostr.blue: BUD-01 OPTIONS feature discovery on a single endpoint path.
    /// Probes supported HTTP methods on `endpoint_path` via `OPTIONS`.
    pub async fn probe_endpoint_methods(&self, endpoint_path: &str) -> Result<Vec<String>, Error> {
        let url = self.base_url.join(endpoint_path.trim_start_matches('/'))?;
        let response = self
            .client
            .request(reqwest::Method::OPTIONS, url)
            .timeout(BLOB_PROBE_TIMEOUT)
            .send()
            .await?;
        if response.status().is_success() {
            Ok(parse_options_methods(response.headers()))
        } else {
            Ok(Vec::new())
        }
    }

    // nostr.blue: BUD-01 concurrent OPTIONS capability discovery across all
    // standard Blossom endpoints (native only; on Web WASM browsers enforce
    // CORS preflights on `fetch(method: "OPTIONS")` which fail on servers whose
    // `Access-Control-Allow-Methods` omits `OPTIONS`, so WASM uses a single
    // CORS-safelisted `GET /` reachability probe instead).
    /// Probes Blossom server reachability and (on native) BUD-01 `OPTIONS` capabilities.
    #[cfg(not(target_arch = "wasm32"))]
    pub async fn probe_capabilities(
        &self,
        probe_pubkey: Option<&PublicKey>,
    ) -> BlossomServerCapabilities {
        let list_path = probe_pubkey.map(|pk| format!("list/{}", pk.to_hex()));
        let list_fut = async {
            match list_path.as_deref() {
                Some(path) => self.probe_endpoint_methods(path).await,
                None => Ok(Vec::new()),
            }
        };
        let (((blob_res, upload_res), (media_res, mirror_res)), (report_res, list_res)) =
            futures_util::future::join(
                futures_util::future::join(
                    futures_util::future::join(
                        self.probe_endpoint_methods(OPTIONS_PROBE_SHA256),
                        self.probe_endpoint_methods("upload"),
                    ),
                    futures_util::future::join(
                        self.probe_endpoint_methods("media"),
                        self.probe_endpoint_methods("mirror"),
                    ),
                ),
                futures_util::future::join(self.probe_endpoint_methods("report"), list_fut),
            )
            .await;

        let reachable = blob_res.is_ok()
            || upload_res.is_ok()
            || media_res.is_ok()
            || mirror_res.is_ok()
            || report_res.is_ok();
        let has = |res: &Result<Vec<String>, Error>, method: &str| -> bool {
            res.as_ref()
                .is_ok_and(|methods| methods.iter().any(|m| m.eq_ignore_ascii_case(method)))
        };

        BlossomServerCapabilities {
            reachable,
            probed_options: reachable,
            get: has(&blob_res, "GET"),
            head: has(&blob_res, "HEAD"),
            bud13_put_hash: has(&blob_res, "PUT"),
            bud13_post_mirror: has(&blob_res, "POST"),
            delete: has(&blob_res, "DELETE"),
            bud02_put_upload: has(&upload_res, "PUT"),
            bud06_head_upload: has(&upload_res, "HEAD"),
            bud05_put_media: has(&media_res, "PUT"),
            bud05_head_media: has(&media_res, "HEAD"),
            bud04_put_mirror: has(&mirror_res, "PUT"),
            bud09_put_report: has(&report_res, "PUT"),
            bud12_list: has(&list_res, "GET"),
        }
    }

    /// On Web WASM, avoid `OPTIONS` probes (which fail browser CORS preflight on
    /// servers that omit `OPTIONS` from `Access-Control-Allow-Methods`) and
    /// instead perform a single CORS-safelisted `GET /` reachability check.
    #[cfg(target_arch = "wasm32")]
    pub async fn probe_capabilities(
        &self,
        _probe_pubkey: Option<&PublicKey>,
    ) -> BlossomServerCapabilities {
        let reachable = self
            .client
            .get(self.base_url.clone())
            .timeout(BLOB_PROBE_TIMEOUT)
            .send()
            .await
            .is_ok();
        BlossomServerCapabilities {
            reachable,
            probed_options: false,
            get: reachable,
            head: reachable,
            ..Default::default()
        }
    }

    // nostr.blue: BUD-11 reusable `list` authorization token scoped to one or
    // more lowercase server domains so listing across multiple auth-requiring
    // servers prompts external signers at most once per session.
    /// Signs a BUD-11 `list` authorization header scoped to `domains`.
    pub async fn sign_list_authorization<T>(
        signer: &T,
        domains: Vec<String>,
        expiration: Timestamp,
        content: impl Into<String>,
    ) -> Result<HeaderValue, Error>
    where
        T: AsyncGetPublicKey + AsyncSignEvent,
    {
        let normalized: Vec<String> = domains
            .into_iter()
            .map(|d| d.trim().to_ascii_lowercase())
            .filter(|d| !d.is_empty())
            .collect();
        let auth = BlossomAuthorization::new(
            content.into(),
            expiration,
            BlossomAuthorizationVerb::List,
            BlossomAuthorizationScope::ServerDomains(normalized),
        );
        Self::build_auth_header(signer, auth).await
    }

    // nostr.blue: zero-re-sign Base64 encoding fallback helpers. Primary BUD-11
    // headers use `URL_SAFE_NO_PAD` per BUD-11. If a legacy server rejects
    // Base64url with `400`/`401`, this re-encodes the exact same signed JSON
    // event as standard Base64 (`STANDARD`) — or vice versa if a caller supplied
    // a legacy standard-Base64 header — without prompting the signer again.
    /// Re-encodes a `"Nostr <standard-base64>"` authorization header as
    /// `"Nostr <base64url-no-pad>"`. Returns `None` if already identical or not
    /// a decodable `Nostr ` standard-Base64 header.
    pub fn reencode_auth_header_url_safe_no_pad(header: &HeaderValue) -> Option<HeaderValue> {
        let raw = header.to_str().ok()?;
        let token = raw.strip_prefix("Nostr ")?;
        let decoded = STANDARD.decode(token.as_bytes()).ok()?;
        let reencoded = URL_SAFE_NO_PAD.encode(&decoded);
        if reencoded == token {
            return None;
        }
        HeaderValue::try_from(format!("Nostr {reencoded}")).ok()
    }

    /// Re-encodes a `"Nostr <base64url-no-pad>"` authorization header as
    /// `"Nostr <standard-base64>"` for legacy server compatibility. Returns
    /// `None` if already identical or not a decodable `Nostr ` Base64url header.
    pub fn reencode_auth_header_standard(header: &HeaderValue) -> Option<HeaderValue> {
        let raw = header.to_str().ok()?;
        let token = raw.strip_prefix("Nostr ")?;
        let decoded = URL_SAFE_NO_PAD.decode(token.as_bytes()).ok()?;
        let reencoded = STANDARD.encode(&decoded);
        if reencoded == token {
            return None;
        }
        HeaderValue::try_from(format!("Nostr {reencoded}")).ok()
    }

    fn retry_auth_headers_if_needed(status: StatusCode, headers: &HeaderMap) -> Option<HeaderMap> {
        if !matches!(status, StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED) {
            return None;
        }
        let existing = headers.get(AUTHORIZATION)?;
        let alt = Self::reencode_auth_header_standard(existing)
            .or_else(|| Self::reencode_auth_header_url_safe_no_pad(existing))?;
        let mut next = headers.clone();
        next.insert(AUTHORIZATION, alt);
        Some(next)
    }

    // nostr.blue: BUD-11 reusable upload authorization token scoped to one or
    // more lowercase server domains and one blob hash. A single signature can
    // authorize PUT /<sha256> on the primary server AND POST /<sha256> / PUT /mirror
    // across all mirror servers.
    /// Signs a BUD-11 `upload` authorization header scoped to `domains` and `sha256`.
    pub async fn sign_upload_authorization<T>(
        signer: &T,
        sha256: Sha256Hash,
        domains: Vec<String>,
        expiration: Timestamp,
        content: impl Into<String>,
    ) -> Result<HeaderValue, Error>
    where
        T: AsyncGetPublicKey + AsyncSignEvent,
    {
        let normalized: Vec<String> = domains
            .into_iter()
            .map(|d| d.trim().to_ascii_lowercase())
            .filter(|d| !d.is_empty())
            .collect();
        let scope = if normalized.is_empty() {
            BlossomAuthorizationScope::BlobSha256Hashes(vec![sha256])
        } else {
            BlossomAuthorizationScope::ServerDomainsAndBlobSha256Hashes {
                domains: normalized,
                hashes: vec![sha256],
            }
        };
        let auth = BlossomAuthorization::new(
            content.into(),
            expiration,
            BlossomAuthorizationVerb::Upload,
            scope,
        );
        Self::build_auth_header(signer, auth).await
    }

    /// Sends a Blossom HTTP request without following redirects automatically.
    ///
    /// On native builds this delegates to `self.client` (configured with
    /// `Policy::none()`). On `wasm32` builds this routes through `web_sys`
    /// Fetch with `RequestRedirect::Manual` and rejects 3xx / `opaqueredirect`
    /// responses so bearer `X-Cashu`, `X-Lightning`, and `Authorization`
    /// headers are never silently forwarded to a redirect target.
    async fn send_no_redirect(
        &self,
        method: Method,
        url: Url,
        headers: HeaderMap,
        body: Option<Bytes>,
        timeout: Option<Duration>,
    ) -> Result<BlossomHttpResponse, Error> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let mut req = self.client.request(method, url).headers(headers);
            if let Some(dur) = timeout {
                req = req.timeout(dur);
            }
            if let Some(bytes) = body {
                req = req.body(bytes);
            }
            Ok(BlossomHttpResponse(req.send().await?))
        }
        #[cfg(target_arch = "wasm32")]
        {
            web_manual_fetch::send(method, url, &headers, body, timeout).await
        }
    }

    // nostr.blue: BUD-13 path-based blob upload (`PUT /<sha256>`) with zero-copy
    // `Bytes` and inline BUD-07 `402 Payment Required` handling.
    /// Uploads a blob via BUD-13 `PUT /<sha256>`, verifying local SHA-256 and
    /// surfacing inline BUD-07 `402 Payment Required` challenges.
    pub async fn upload_blob_at_hash_or_402<T>(
        &self,
        sha256: Sha256Hash,
        data: Bytes,
        content_type: Option<String>,
        authorization_options: Option<BlossomAuthorizationOptions>,
        signer: Option<&T>,
        payment: Option<&BlossomPaymentProof>,
    ) -> Result<BlossomUploadOutcome, Error>
    where
        T: AsyncGetPublicKey + AsyncSignEvent,
    {
        let computed = Sha256Hash::hash(&data);
        if computed != sha256 {
            return Err(Error::new(
                ErrorKind::Invalid,
                format!(
                    "BUD-13 local hash mismatch: expected {sha256}, computed {computed}"
                ),
            ));
        }
        let url: Url = self.base_url.join(&sha256.to_string())?;
        let data_len = data.len();
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_LENGTH, HeaderValue::from(data_len));
        if let Some(ct) = content_type {
            headers.insert(CONTENT_TYPE, HeaderValue::from_str(&ct)?);
        }
        Self::add_payment_header(&mut headers, payment)?;
        self.add_authorization_header(
            &mut headers,
            BlossomAuthorizationVerb::Upload,
            "Blossom upload authorization",
            BlossomAuthorizationScope::BlobSha256Hashes(vec![sha256]),
            authorization_options,
            signer,
        )
        .await?;

        let mut response = self
            .send_no_redirect(
                Method::PUT,
                url.clone(),
                headers.clone(),
                Some(data.clone()),
                None,
            )
            .await?;
        if let Some(alt_headers) = Self::retry_auth_headers_if_needed(response.status(), &headers) {
            response = self
                .send_no_redirect(Method::PUT, url, alt_headers, Some(data), None)
                .await?;
        }

        match response.status() {
            StatusCode::OK | StatusCode::CREATED => {
                let descriptor: BlobDescriptor = response.read_descriptor_bounded().await?;
                if descriptor.sha256 != sha256 {
                    return Err(Error::new(
                        ErrorKind::Invalid,
                        format!(
                            "BUD-13 violation: server stored different bytes \
                             (expected sha256 {sha256}, descriptor says {})",
                            descriptor.sha256
                        ),
                    ));
                }
                Self::validate_descriptor_url_with_onion(
                    &descriptor.url,
                    &self.base_url,
                    self.allow_onion,
                )?;
                Ok(BlossomUploadOutcome::Uploaded(descriptor))
            }
            StatusCode::PAYMENT_REQUIRED => {
                let (requests, _reason) = parse_payment_request_headers(response.headers());
                if !requests.is_empty() {
                    Ok(BlossomUploadOutcome::PaymentRequired(requests))
                } else {
                    Err(response.into_error("Failed to upload blob"))
                }
            }
            _ => Err(response.into_error("Failed to upload blob")),
        }
    }

    // nostr.blue: BUD-13 multi-source mirroring (`POST /<sha256>`) accepting
    // newline-separated HTTP(S) URLs and/or matching BUD-10 `blossom:` URIs.
    /// Mirrors a blob via BUD-13 `POST /<sha256>` with one or more HTTP(S) URLs
    /// or matching BUD-10 `blossom:` URIs, surfacing inline BUD-07 `402` challenges.
    pub async fn mirror_blob_at_hash_or_402<T>(
        &self,
        sha256: Sha256Hash,
        sources: &[String],
        authorization_options: Option<BlossomAuthorizationOptions>,
        signer: Option<&T>,
        payment: Option<&BlossomPaymentProof>,
    ) -> Result<BlossomTransferOutcome<BlobDescriptor>, Error>
    where
        T: AsyncGetPublicKey + AsyncSignEvent,
    {
        let mut cleaned = Vec::with_capacity(sources.len());
        for raw in sources {
            if raw.bytes().any(|b| b.is_ascii_control()) {
                return Err(Error::with_static_message(
                    ErrorKind::Invalid,
                    "BUD-13 mirror source must not contain newlines or control characters",
                ));
            }
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.bytes().any(|b| b.is_ascii_whitespace()) {
                return Err(Error::with_static_message(
                    ErrorKind::Invalid,
                    "BUD-13 mirror source must not contain whitespace",
                ));
            }
            if trimmed.starts_with("blossom:") {
                let parsed: BlossomUri = trimmed.parse()?;
                if parsed.sha256 != sha256 {
                    return Err(Error::with_static_message(
                        ErrorKind::Invalid,
                        "BUD-13 blossom URI sha256 does not match target path hash",
                    ));
                }
                for hint in &parsed.servers {
                    let hint_trimmed = hint.trim();
                    let hint_candidate = if hint_trimmed.contains("://") {
                        hint_trimmed.to_string()
                    } else {
                        format!("https://{hint_trimmed}/")
                    };
                    let hint_url = Url::parse(&hint_candidate).map_err(|_| {
                        Error::with_static_message(
                            ErrorKind::Invalid,
                            "BUD-13 blossom URI contains an invalid xs server hint",
                        )
                    })?;
                    if !matches!(hint_url.scheme(), "http" | "https")
                        || hint_url.host().is_none()
                        || !hint_url.username().is_empty()
                        || hint_url.password().is_some()
                        || !Self::is_public_blossom_host_with_onion(&hint_url, self.allow_onion)
                    {
                        return Err(Error::with_static_message(
                            ErrorKind::Invalid,
                            "BUD-13 blossom URI xs hint targets a private, local, or disallowed host",
                        ));
                    }
                }
                cleaned.push(parsed.to_string());
            } else {
                let parsed = Url::parse(trimmed)?;
                if !matches!(parsed.scheme(), "http" | "https")
                    || parsed.host().is_none()
                    || !parsed.username().is_empty()
                    || parsed.password().is_some()
                {
                    return Err(Error::with_static_message(
                        ErrorKind::Invalid,
                        "BUD-13 mirror source must be an http(s) URL without credentials or a blossom: URI",
                    ));
                }
                if !Self::is_public_blossom_host_with_onion(&parsed, self.allow_onion) {
                    return Err(Error::with_static_message(
                        ErrorKind::Invalid,
                        "BUD-13 mirror source targets a private, local, or unproxied .onion host",
                    ));
                }
                cleaned.push(parsed.to_string());
            }
        }
        if cleaned.is_empty() {
            return Err(Error::with_static_message(
                ErrorKind::Invalid,
                "BUD-13 mirror requires at least one valid source reference",
            ));
        }

        let body = Bytes::from(cleaned.join("\n"));
        let url: Url = self.base_url.join(&sha256.to_string())?;
        let mut headers = HeaderMap::new();
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        );
        headers.insert(CONTENT_LENGTH, HeaderValue::from(body.len()));
        Self::add_payment_header(&mut headers, payment)?;
        self.add_authorization_header(
            &mut headers,
            BlossomAuthorizationVerb::Upload,
            "Blossom mirror authorization",
            BlossomAuthorizationScope::BlobSha256Hashes(vec![sha256]),
            authorization_options,
            signer,
        )
        .await?;

        let mut response = self
            .send_no_redirect(
                Method::POST,
                url.clone(),
                headers.clone(),
                Some(body.clone()),
                None,
            )
            .await?;
        if let Some(alt_headers) = Self::retry_auth_headers_if_needed(response.status(), &headers) {
            response = self
                .send_no_redirect(Method::POST, url, alt_headers, Some(body), None)
                .await?;
        }

        match response.status() {
            StatusCode::OK | StatusCode::CREATED => {
                let descriptor: BlobDescriptor = response.read_descriptor_bounded().await?;
                if descriptor.sha256 != sha256 {
                    return Err(Error::new(
                        ErrorKind::Invalid,
                        format!(
                            "BUD-13 mirror hash mismatch: expected {sha256}, descriptor says {}",
                            descriptor.sha256
                        ),
                    ));
                }
                Self::validate_descriptor_url_with_onion(
                    &descriptor.url,
                    &self.base_url,
                    self.allow_onion,
                )?;
                Ok(BlossomTransferOutcome::Ok(descriptor))
            }
            StatusCode::PAYMENT_REQUIRED => {
                let (requests, _reason) = parse_payment_request_headers(response.headers());
                if !requests.is_empty() {
                    Ok(BlossomTransferOutcome::PaymentRequired(requests))
                } else {
                    Err(response.into_error("Failed to mirror blob"))
                }
            }
            _ => Err(response.into_error("Failed to mirror blob")),
        }
    }

    /// Builds the reqwest client
    fn build_client() -> reqwest::Result<reqwest::Client> {
        let builder = reqwest::Client::builder();
        #[cfg(not(target_arch = "wasm32"))]
        let builder = builder.redirect(Policy::none());
        builder.build()
    }

    /// Uploads a blob to the Blossom server.
    ///
    /// <https://github.com/hzrd149/blossom/blob/master/buds/12.md>
    pub async fn upload_blob<T>(
        &self,
        data: Bytes,
        content_type: Option<String>,
        authorization_options: Option<BlossomAuthorizationOptions>,
        signer: Option<&T>,
    ) -> Result<BlobDescriptor, Error>
    where
        T: AsyncGetPublicKey + AsyncSignEvent,
    {
        self.upload_blob_with_payment(data, content_type, authorization_options, signer, None)
            .await
    }

    /// Uploads a blob with an optional BUD-07 payment proof, surfacing inline
    /// `402 Payment Required` payment-request headers directly without requiring
    /// a separate `HEAD /upload` preflight endpoint.
    pub async fn upload_blob_with_payment_or_402<T>(
        &self,
        data: Bytes,
        content_type: Option<String>,
        authorization_options: Option<BlossomAuthorizationOptions>,
        signer: Option<&T>,
        payment: Option<&BlossomPaymentProof>,
    ) -> Result<BlossomUploadOutcome, Error>
    where
        T: AsyncGetPublicKey + AsyncSignEvent,
    {
        let url: Url = self.base_url.join("upload")?;

        let hash: Sha256Hash = Sha256Hash::hash(&data);
        let file_hashes: Vec<Sha256Hash> = vec![hash];

        let data_len = data.len();
        let mut headers = HeaderMap::new();

        headers.insert(CONTENT_LENGTH, HeaderValue::from(data_len));
        headers.insert("X-SHA-256", HeaderValue::from_str(&hash.to_string())?);

        if let Some(ct) = content_type {
            headers.insert(CONTENT_TYPE, HeaderValue::from_str(&ct)?);
        }
        Self::add_payment_header(&mut headers, payment)?;

        self.add_authorization_header(
            &mut headers,
            BlossomAuthorizationVerb::Upload,
            "Blossom upload authorization",
            BlossomAuthorizationScope::BlobSha256Hashes(file_hashes),
            authorization_options,
            signer,
        )
        .await?;

        let mut response = self
            .send_no_redirect(
                Method::PUT,
                url.clone(),
                headers.clone(),
                Some(data.clone()),
                None,
            )
            .await?;
        if let Some(alt_headers) = Self::retry_auth_headers_if_needed(response.status(), &headers) {
            response = self
                .send_no_redirect(Method::PUT, url, alt_headers, Some(data), None)
                .await?;
        }

        match response.status() {
            StatusCode::OK | StatusCode::CREATED => {
                let descriptor: BlobDescriptor = response.read_descriptor_bounded().await?;
                if descriptor.sha256 != hash {
                    return Err(Error::new(
                        ErrorKind::Invalid,
                        format!(
                            "BUD-02 violation: server stored different bytes \
                             (expected sha256 {hash}, descriptor says {})",
                            descriptor.sha256
                        ),
                    ));
                }
                Self::validate_descriptor_url_with_onion(
                    &descriptor.url,
                    &self.base_url,
                    self.allow_onion,
                )?;
                Ok(BlossomUploadOutcome::Uploaded(descriptor))
            }
            StatusCode::PAYMENT_REQUIRED => {
                let (requests, _reason) = parse_payment_request_headers(response.headers());
                if !requests.is_empty() {
                    Ok(BlossomUploadOutcome::PaymentRequired(requests))
                } else {
                    Err(response.into_error("Failed to upload blob"))
                }
            }
            _ => Err(response.into_error("Failed to upload blob")),
        }
    }

    /// Uploads a blob with an optional BUD-07 payment proof.
    pub async fn upload_blob_with_payment<T>(
        &self,
        data: Bytes,
        content_type: Option<String>,
        authorization_options: Option<BlossomAuthorizationOptions>,
        signer: Option<&T>,
        payment: Option<&BlossomPaymentProof>,
    ) -> Result<BlobDescriptor, Error>
    where
        T: AsyncGetPublicKey + AsyncSignEvent,
    {
        let url: Url = self.base_url.join("upload")?;

        let hash: Sha256Hash = Sha256Hash::hash(&data);
        let file_hashes: Vec<Sha256Hash> = vec![hash];

        let data_len = data.len();
        let mut headers = HeaderMap::new();

        headers.insert(CONTENT_LENGTH, HeaderValue::from(data_len));
        headers.insert("X-SHA-256", HeaderValue::from_str(&hash.to_string())?);

        if let Some(ct) = content_type {
            headers.insert(CONTENT_TYPE, HeaderValue::from_str(&ct)?);
        }
        Self::add_payment_header(&mut headers, payment)?;

        self.add_authorization_header(
            &mut headers,
            BlossomAuthorizationVerb::Upload,
            "Blossom upload authorization",
            BlossomAuthorizationScope::BlobSha256Hashes(file_hashes),
            authorization_options,
            signer,
        )
        .await?;

        let mut response = self
            .send_no_redirect(
                Method::PUT,
                url.clone(),
                headers.clone(),
                Some(data.clone()),
                None,
            )
            .await?;
        if let Some(alt_headers) = Self::retry_auth_headers_if_needed(response.status(), &headers) {
            response = self
                .send_no_redirect(Method::PUT, url, alt_headers, Some(data), None)
                .await?;
        }

        match response.status() {
            StatusCode::OK | StatusCode::CREATED => {
                let descriptor: BlobDescriptor = response.read_descriptor_bounded().await?;
                // nostr.blue: BUD-02 — the server MUST NOT modify the blob on
                // PUT /upload. A descriptor whose hash differs from the
                // locally computed one describes different bytes (buggy or
                // hostile server), so reject it instead of trusting it.
                if descriptor.sha256 != hash {
                    return Err(Error::new(
                        ErrorKind::Invalid,
                        format!(
                            "BUD-02 violation: server stored different bytes \
                             (expected sha256 {hash}, descriptor says {})",
                            descriptor.sha256
                        ),
                    ));
                }
                // nostr.blue: the descriptor URL must be absolute http(s) and
                // served from the upload server's own origin — rejects
                // javascript:/data:/attacker-origin descriptors.
                Self::validate_descriptor_url_with_onion(
                    &descriptor.url,
                    &self.base_url,
                    self.allow_onion,
                )?;
                Ok(descriptor)
            }
            _ => Err(response.into_error("Failed to upload blob")),
        }
    }

    /// Checks whether the server would accept a blob upload without sending its body.
    ///
    /// This implements the optional BUD-06 `HEAD /upload` preflight endpoint.
    pub async fn upload_requirements<T>(
        &self,
        sha256: Sha256Hash,
        size: u64,
        content_type: Option<&str>,
        authorization_options: Option<BlossomAuthorizationOptions>,
        signer: Option<&T>,
    ) -> Result<BlossomPreflight, Error>
    where
        T: AsyncGetPublicKey + AsyncSignEvent,
    {
        self.preflight(
            "upload",
            sha256,
            size,
            content_type,
            BlossomAuthorizationVerb::Upload,
            authorization_options,
            signer,
        )
        .await
    }

    /// Lists blobs uploaded by a specific pubkey.
    ///
    /// <https://github.com/hzrd149/blossom/blob/master/buds/02.md>
    pub async fn list_blobs<T>(
        &self,
        pubkey: &PublicKey,
        since: Option<Timestamp>,
        until: Option<Timestamp>,
        authorization_options: Option<BlossomAuthorizationOptions>,
        signer: Option<&T>,
    ) -> Result<Vec<BlobDescriptor>, Error>
    where
        T: AsyncGetPublicKey + AsyncSignEvent,
    {
        let mut url: Url = self.base_url.join(&format!("list/{}", pubkey.to_hex()))?;

        if let Some(since) = since {
            url.query_pairs_mut()
                .append_pair("since", since.to_string().as_str());
        }

        if let Some(until) = until {
            url.query_pairs_mut()
                .append_pair("until", until.to_string().as_str());
        }

        let mut headers = HeaderMap::new();

        self.add_authorization_header(
            &mut headers,
            BlossomAuthorizationVerb::List,
            "Blossom list authorization",
            BlossomAuthorizationScope::ServerUrl(self.base_url.clone()),
            authorization_options,
            signer,
        )
        .await?;

        let mut response = self
            .send_no_redirect(
                Method::GET,
                url.clone(),
                headers.clone(),
                None,
                Some(BLOB_FETCH_TIMEOUT),
            )
            .await?;
        if let Some(alt_headers) = Self::retry_auth_headers_if_needed(response.status(), &headers) {
            response = self
                .send_no_redirect(
                    Method::GET,
                    url,
                    alt_headers,
                    None,
                    Some(BLOB_FETCH_TIMEOUT),
                )
                .await?;
        }

        match response.status() {
            StatusCode::OK => {
                let descriptors: Vec<BlobDescriptor> =
                    response.json(MAX_LIST_RESPONSE_BYTES).await?;
                for descriptor in &descriptors {
                    Self::validate_descriptor_url_with_onion(
                        &descriptor.url,
                        &self.base_url,
                        self.allow_onion,
                    )?;
                }
                Ok(descriptors)
            }
            _ => Err(response.into_error("Failed to list blobs")),
        }
    }

    /// Lists one cursor-paginated page of blobs according to BUD-12.
    pub async fn list_blobs_page<T>(
        &self,
        pubkey: &PublicKey,
        options: BlossomListOptions,
        authorization_options: Option<BlossomAuthorizationOptions>,
        signer: Option<&T>,
        payment: Option<&BlossomPaymentProof>,
    ) -> Result<Vec<BlobDescriptor>, Error>
    where
        T: AsyncGetPublicKey + AsyncSignEvent,
    {
        match self
            .list_blobs_page_or_402(pubkey, options, authorization_options, signer, payment)
            .await?
        {
            BlossomTransferOutcome::Ok(page) => Ok(page),
            BlossomTransferOutcome::PaymentRequired(_) => Err(Error::with_static_message(
                ErrorKind::Http,
                "Failed to list blobs: 402 Payment Required",
            )),
        }
    }

    // nostr.blue: BUD-12 + BUD-07 cursor-paginated listing with inline 402 surfacing.
    /// Lists one cursor-paginated page of blobs according to BUD-12, surfacing
    /// inline BUD-07 `402 Payment Required` challenges.
    pub async fn list_blobs_page_or_402<T>(
        &self,
        pubkey: &PublicKey,
        options: BlossomListOptions,
        authorization_options: Option<BlossomAuthorizationOptions>,
        signer: Option<&T>,
        payment: Option<&BlossomPaymentProof>,
    ) -> Result<BlossomTransferOutcome<Vec<BlobDescriptor>>, Error>
    where
        T: AsyncGetPublicKey + AsyncSignEvent,
    {
        let mut url = self.base_url.join(&format!("list/{}", pubkey.to_hex()))?;
        {
            let mut query = url.query_pairs_mut();
            if let Some(cursor) = options.cursor {
                query.append_pair("cursor", &cursor.to_string());
            }
            if let Some(limit) = options.limit {
                query.append_pair("limit", &limit.to_string());
            }
            if let Some(since) = options.since {
                query.append_pair("since", &since.to_string());
            }
            if let Some(until) = options.until {
                query.append_pair("until", &until.to_string());
            }
        }

        let mut headers = HeaderMap::new();
        Self::add_payment_header(&mut headers, payment)?;
        self.add_authorization_header(
            &mut headers,
            BlossomAuthorizationVerb::List,
            "Blossom list authorization",
            BlossomAuthorizationScope::ServerUrl(self.base_url.clone()),
            authorization_options,
            signer,
        )
        .await?;
        let mut response = self
            .send_no_redirect(
                Method::GET,
                url.clone(),
                headers.clone(),
                None,
                Some(BLOB_FETCH_TIMEOUT),
            )
            .await?;
        if let Some(alt_headers) = Self::retry_auth_headers_if_needed(response.status(), &headers) {
            response = self
                .send_no_redirect(
                    Method::GET,
                    url,
                    alt_headers,
                    None,
                    Some(BLOB_FETCH_TIMEOUT),
                )
                .await?;
        }
        match response.status() {
            StatusCode::OK => {
                let descriptors: Vec<BlobDescriptor> =
                    response.json(MAX_LIST_RESPONSE_BYTES).await?;
                for descriptor in &descriptors {
                    Self::validate_descriptor_url_with_onion(
                        &descriptor.url,
                        &self.base_url,
                        self.allow_onion,
                    )?;
                }
                Ok(BlossomTransferOutcome::Ok(descriptors))
            }
            StatusCode::PAYMENT_REQUIRED => {
                let (requests, _reason) = parse_payment_request_headers(response.headers());
                if !requests.is_empty() {
                    Ok(BlossomTransferOutcome::PaymentRequired(requests))
                } else {
                    Err(response.into_error("Failed to list blobs"))
                }
            }
            _ => Err(response.into_error("Failed to list blobs")),
        }
    }

    /// Retrieves a blob from the Blossom server, with optional authorization.
    ///
    /// <https://github.com/hzrd149/blossom/blob/master/buds/01.md>
    pub async fn get_blob<T>(
        &self,
        sha256: Sha256Hash,
        range: Option<String>,
        authorization_options: Option<BlossomAuthorizationOptions>,
        signer: Option<&T>,
    ) -> Result<Vec<u8>, Error>
    where
        T: AsyncGetPublicKey + AsyncSignEvent,
    {
        self.get_blob_with_payment(sha256, range, authorization_options, signer, None)
            .await
    }

    /// Retrieves a blob with an optional BUD-07 payment proof.
    pub async fn get_blob_with_payment<T>(
        &self,
        sha256: Sha256Hash,
        range: Option<String>,
        authorization_options: Option<BlossomAuthorizationOptions>,
        signer: Option<&T>,
        payment: Option<&BlossomPaymentProof>,
    ) -> Result<Vec<u8>, Error>
    where
        T: AsyncGetPublicKey + AsyncSignEvent,
    {
        match self
            .get_blob_with_payment_or_402(sha256, range, authorization_options, signer, payment)
            .await?
        {
            BlossomTransferOutcome::Ok(bytes) => Ok(bytes),
            BlossomTransferOutcome::PaymentRequired(_) => Err(Error::with_static_message(
                ErrorKind::Http,
                "Failed to get blob: 402 Payment Required",
            )),
        }
    }

    // nostr.blue: BUD-01 + BUD-07 paid download with upstream 7163d31b redirect
    // path-hash enforcement and sticky cross-origin/scheme-downgrade header stripping.
    /// Retrieves a blob with an optional BUD-07 payment proof, surfacing inline
    /// `402 Payment Required` payment requests.
    pub async fn get_blob_with_payment_or_402<T>(
        &self,
        sha256: Sha256Hash,
        range: Option<String>,
        authorization_options: Option<BlossomAuthorizationOptions>,
        signer: Option<&T>,
        payment: Option<&BlossomPaymentProof>,
    ) -> Result<BlossomTransferOutcome<Vec<u8>>, Error>
    where
        T: AsyncGetPublicKey + AsyncSignEvent,
    {
        let url: Url = self.base_url.join(sha256.to_string().as_str())?;

        // nostr.blue: bound every fetch (per-request timeout + capped body —
        // see BLOB_FETCH_TIMEOUT / BLOB_FETCH_HARD_CAP).
        let mut headers = HeaderMap::new();

        let verify_hash = range.is_none();
        if let Some(range_value) = range {
            headers.insert(RANGE, HeaderValue::from_str(&range_value)?);
        }
        Self::add_payment_header(&mut headers, payment)?;
        self.add_authorization_header(
            &mut headers,
            BlossomAuthorizationVerb::Get,
            "Blossom get authorization",
            BlossomAuthorizationScope::BlobSha256Hashes(vec![sha256]),
            authorization_options,
            signer,
        )
        .await?;

        let mut response = self
            .send_no_redirect(
                Method::GET,
                url.clone(),
                headers.clone(),
                None,
                Some(BLOB_FETCH_TIMEOUT),
            )
            .await?;
        if let Some(alt_headers) = Self::retry_auth_headers_if_needed(response.status(), &headers) {
            headers = alt_headers;
            response = self
                .send_no_redirect(
                    Method::GET,
                    url.clone(),
                    headers.clone(),
                    None,
                    Some(BLOB_FETCH_TIMEOUT),
                )
                .await?;
        }

        #[cfg(not(target_arch = "wasm32"))]
        let response = BlossomHttpResponse(
            follow_same_hash_redirects_from_response(
                &self.client,
                Method::GET,
                &url,
                response.0,
                headers,
                sha256,
                Some(BLOB_FETCH_TIMEOUT),
                self.allow_onion,
            )
            .await?,
        );
        #[cfg(target_arch = "wasm32")]
        let _ = (&url, &headers);

        if response.status().is_redirection() {
            return Err(Error::with_static_message(
                ErrorKind::Invalid,
                "Too many blob redirects",
            ));
        }

        match response.status() {
            StatusCode::OK | StatusCode::PARTIAL_CONTENT => {
                if response.content_length().is_some_and(|len| len > BLOB_FETCH_HARD_CAP) {
                    return Err(Error::new(
                        ErrorKind::Invalid,
                        format!("Blob exceeds the {}-byte download cap", BLOB_FETCH_HARD_CAP),
                    ));
                }
                let data = response.read_body_capped(BLOB_FETCH_HARD_CAP).await?;
                if verify_hash && Sha256Hash::hash(&data) != sha256 {
                    return Err(Error::with_static_message(
                        ErrorKind::Invalid,
                        "Downloaded blob does not match requested SHA256",
                    ));
                }
                Ok(BlossomTransferOutcome::Ok(data))
            }
            StatusCode::PAYMENT_REQUIRED => {
                let (requests, _reason) = parse_payment_request_headers(response.headers());
                if !requests.is_empty() {
                    Ok(BlossomTransferOutcome::PaymentRequired(requests))
                } else {
                    Err(response.into_error("Failed to get blob"))
                }
            }
            _ => Err(response.into_error("Failed to get blob")),
        }
    }

    /// Checks if a blob exists on the Blossom server.
    ///
    /// <https://github.com/hzrd149/blossom/blob/master/buds/01.md>
    pub async fn has_blob<T>(
        &self,
        sha256: Sha256Hash,
        authorization_options: Option<BlossomAuthorizationOptions>,
        signer: Option<&T>,
    ) -> Result<bool, Error>
    where
        T: AsyncGetPublicKey + AsyncSignEvent,
    {
        // nostr.blue: `Some` from `head_blob` = server answered 200 OK.
        Ok(self
            .head_blob(sha256, authorization_options, signer)
            .await?
            .is_some())
    }

    /// Checks if a blob exists and reports the server's `Content-Length`.
    ///
    /// # nostr.blue
    /// A bare HEAD 200 is not proof a blob exists — SPA-fallback origins
    /// answer 200 to every HEAD, which used to cancel uploads silently.
    /// Returns `Ok(Some(len))` for a 200 with a readable Content-Length,
    /// `Ok(None)` when the blob is absent (404) or present without a
    /// readable size, and `Err` for anything inconclusive (5xx, network).
    /// Callers should only trust a dedupe shortcut when `len` matches the
    /// size of the bytes they are holding.
    pub async fn has_blob_with_size<T>(
        &self,
        sha256: Sha256Hash,
        authorization_options: Option<BlossomAuthorizationOptions>,
        signer: Option<&T>,
    ) -> Result<Option<u64>, Error>
    where
        T: AsyncGetPublicKey + AsyncSignEvent,
    {
        Ok(self
            .head_blob(sha256, authorization_options, signer)
            .await?
            .flatten())
    }

    // nostr.blue: BUD-01 HEAD /<sha256> metadata probe returning size, MIME,
    // Accept-Ranges, advisory RFC 8594 Sunset, and BUD-07 402 payment requests.
    /// Probes blob metadata via `HEAD /<sha256>`, including advisory `Sunset`
    /// expiration headers and `402 Payment Required` download challenges.
    pub async fn head_blob_metadata<T>(
        &self,
        sha256: Sha256Hash,
        authorization_options: Option<BlossomAuthorizationOptions>,
        signer: Option<&T>,
    ) -> Result<BlobHeadInfo, Error>
    where
        T: AsyncGetPublicKey + AsyncSignEvent,
    {
        let url: Url = self.base_url.join(sha256.to_string().as_str())?;
        let mut headers = HeaderMap::new();
        self.add_authorization_header(
            &mut headers,
            BlossomAuthorizationVerb::Get,
            "Blossom get authorization",
            BlossomAuthorizationScope::BlobSha256Hashes(vec![sha256]),
            authorization_options,
            signer,
        )
        .await?;

        let mut response = self
            .send_no_redirect(
                Method::HEAD,
                url.clone(),
                headers.clone(),
                None,
                Some(BLOB_PROBE_TIMEOUT),
            )
            .await?;
        if let Some(alt_headers) = Self::retry_auth_headers_if_needed(response.status(), &headers) {
            headers = alt_headers;
            response = self
                .send_no_redirect(
                    Method::HEAD,
                    url.clone(),
                    headers.clone(),
                    None,
                    Some(BLOB_PROBE_TIMEOUT),
                )
                .await?;
        }
        #[cfg(not(target_arch = "wasm32"))]
        let response = BlossomHttpResponse(
            follow_same_hash_redirects_from_response(
                &self.client,
                Method::HEAD,
                &url,
                response.0,
                headers,
                sha256,
                Some(BLOB_PROBE_TIMEOUT),
                self.allow_onion,
            )
            .await?,
        );
        #[cfg(target_arch = "wasm32")]
        let _ = (&url, &headers);

        let reason = response
            .headers()
            .get("x-reason")
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned);

        match response.status() {
            StatusCode::OK => {
                let content_length = headers_content_length(response.headers());
                let content_type = response
                    .headers()
                    .get(CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .map(ToOwned::to_owned);
                let accept_ranges = response
                    .headers()
                    .get(ACCEPT_RANGES)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v.to_ascii_lowercase().contains("bytes"));
                let sunset = response
                    .headers()
                    .get("sunset")
                    .and_then(|v| v.to_str().ok())
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty());
                Ok(BlobHeadInfo {
                    exists: true,
                    content_length,
                    content_type,
                    accept_ranges,
                    sunset,
                    payment_required: None,
                    reason,
                })
            }
            StatusCode::NOT_FOUND | StatusCode::GONE => Ok(BlobHeadInfo {
                exists: false,
                reason,
                ..Default::default()
            }),
            StatusCode::PAYMENT_REQUIRED => {
                let (requests, pay_reason) = parse_payment_request_headers(response.headers());
                let valid = (!requests.is_empty()).then_some(requests);
                Ok(BlobHeadInfo {
                    exists: true,
                    payment_required: valid,
                    reason: pay_reason.or(reason),
                    ..Default::default()
                })
            }
            _ => Err(response.into_error("Unexpected HTTP status code")),
        }
    }

    // nostr.blue: shared HEAD /<sha256> probe backing `has_blob` and
    // `has_blob_with_size`. Ok(Some(None)) = 200 without a readable
    // Content-Length, Ok(None) = 404.
    async fn head_blob<T>(
        &self,
        sha256: Sha256Hash,
        authorization_options: Option<BlossomAuthorizationOptions>,
        signer: Option<&T>,
    ) -> Result<Option<Option<u64>>, Error>
    where
        T: AsyncGetPublicKey + AsyncSignEvent,
    {
        let info = self
            .head_blob_metadata(sha256, authorization_options, signer)
            .await?;
        if info.exists && info.payment_required.is_none() {
            Ok(Some(info.content_length))
        } else if !info.exists {
            Ok(None)
        } else {
            Err(Error::with_static_message(
                ErrorKind::Http,
                "Unexpected HTTP status code: 402 Payment Required",
            ))
        }
    }

    /// Deletes a blob from the Blossom server.
    ///
    /// <https://github.com/hzrd149/blossom/blob/master/buds/02.md>
    pub async fn delete_blob<T>(
        &self,
        sha256: Sha256Hash,
        authorization_options: Option<BlossomAuthorizationOptions>,
        signer: &T,
    ) -> Result<(), Error>
    where
        T: AsyncGetPublicKey + AsyncSignEvent,
    {
        self.delete_blob_with_payment(sha256, authorization_options, signer, None)
            .await
    }

    /// Deletes a blob with an optional BUD-07 payment proof.
    pub async fn delete_blob_with_payment<T>(
        &self,
        sha256: Sha256Hash,
        authorization_options: Option<BlossomAuthorizationOptions>,
        signer: &T,
        payment: Option<&BlossomPaymentProof>,
    ) -> Result<(), Error>
    where
        T: AsyncGetPublicKey + AsyncSignEvent,
    {
        match self
            .delete_blob_with_payment_or_402(sha256, authorization_options, signer, payment)
            .await?
        {
            BlossomTransferOutcome::Ok(()) => Ok(()),
            BlossomTransferOutcome::PaymentRequired(_) => Err(Error::with_static_message(
                ErrorKind::Http,
                "Failed to delete blob: 402 Payment Required",
            )),
        }
    }

    // nostr.blue: BUD-11/BUD-12 hardened delete — always scoped strictly to THIS
    // server's domain + single `sha256` (never reuses multi-server tokens or
    // unscoped delete tokens), and surfaces inline BUD-07 `402` challenges.
    /// Deletes a blob with an optional BUD-07 payment proof, strictly scoping
    /// the BUD-11 authorization token to this server domain and single `sha256`.
    pub async fn delete_blob_with_payment_or_402<T>(
        &self,
        sha256: Sha256Hash,
        authorization_options: Option<BlossomAuthorizationOptions>,
        signer: &T,
        payment: Option<&BlossomPaymentProof>,
    ) -> Result<BlossomTransferOutcome<()>, Error>
    where
        T: AsyncGetPublicKey + AsyncSignEvent,
    {
        let url: Url = self.base_url.join(sha256.to_string().as_str())?;
        let mut headers = HeaderMap::new();
        let strict_scope = match self.base_url.host_str() {
            Some(host) => BlossomAuthorizationScope::ServerDomainsAndBlobSha256Hashes {
                domains: vec![host.to_ascii_lowercase()],
                hashes: vec![sha256],
            },
            None => BlossomAuthorizationScope::BlobSha256Hashes(vec![sha256]),
        };
        let default_auth = self.default_auth(
            BlossomAuthorizationVerb::Delete,
            "Blossom delete authorization",
            strict_scope,
        );
        // Never allow callers to widen a delete token's server scope or reuse
        // a multi-server token (BUD-11 security consideration).
        let sanitized_opts = authorization_options.map(|mut opts| {
            opts.server_domains = None;
            opts.pre_signed_auth = None;
            opts
        });
        let final_auth = sanitized_opts
            .map(|opts| Self::update_authorization_fixture(&default_auth, opts))
            .unwrap_or(default_auth);

        let auth_header = Self::build_auth_header(signer, final_auth).await?;
        headers.insert(AUTHORIZATION, auth_header);
        Self::add_payment_header(&mut headers, payment)?;

        let mut response = self
            .send_no_redirect(Method::DELETE, url.clone(), headers.clone(), None, None)
            .await?;
        if let Some(alt_headers) = Self::retry_auth_headers_if_needed(response.status(), &headers) {
            response = self
                .send_no_redirect(Method::DELETE, url, alt_headers, None, None)
                .await?;
        }

        if response.status().is_success() {
            Ok(BlossomTransferOutcome::Ok(()))
        } else if response.status() == StatusCode::PAYMENT_REQUIRED {
            let (requests, _reason) = parse_payment_request_headers(response.headers());
            if !requests.is_empty() {
                Ok(BlossomTransferOutcome::PaymentRequired(requests))
            } else {
                Err(response.into_error("Failed to delete blob"))
            }
        } else {
            Err(response.into_error("Failed to delete blob"))
        }
    }

    /// Mirrors an existing blob from its public URL.
    ///
    /// This implements BUD-04. The authorization uses the `upload` verb and the
    /// mirrored blob's hash as required by BUD-11.
    pub async fn mirror_blob<T>(
        &self,
        blob: &BlobDescriptor,
        authorization_options: Option<BlossomAuthorizationOptions>,
        signer: Option<&T>,
        payment: Option<&BlossomPaymentProof>,
    ) -> Result<BlobDescriptor, Error>
    where
        T: AsyncGetPublicKey + AsyncSignEvent,
    {
        match self
            .mirror_blob_or_402(blob, authorization_options, signer, payment)
            .await?
        {
            BlossomTransferOutcome::Ok(desc) => Ok(desc),
            BlossomTransferOutcome::PaymentRequired(_) => Err(Error::with_static_message(
                ErrorKind::Http,
                "Failed to mirror blob: 402 Payment Required",
            )),
        }
    }

    // nostr.blue: BUD-04 mirror with inline BUD-07 402 surfacing and BUD-11
    // single-sign upload token reuse.
    /// Mirrors an existing blob via BUD-04 `PUT /mirror`, surfacing inline
    /// BUD-07 `402 Payment Required` challenges.
    pub async fn mirror_blob_or_402<T>(
        &self,
        blob: &BlobDescriptor,
        authorization_options: Option<BlossomAuthorizationOptions>,
        signer: Option<&T>,
        payment: Option<&BlossomPaymentProof>,
    ) -> Result<BlossomTransferOutcome<BlobDescriptor>, Error>
    where
        T: AsyncGetPublicKey + AsyncSignEvent,
    {
        #[derive(Serialize)]
        struct MirrorRequest<'a> {
            url: &'a Url,
        }

        if !matches!(blob.url.scheme(), "http" | "https")
            || blob.url.host().is_none()
            || !blob.url.username().is_empty()
            || blob.url.password().is_some()
            || blob.url.as_str().bytes().any(|b| b.is_ascii_control())
            || !Self::is_public_blossom_host_with_onion(&blob.url, self.allow_onion)
        {
            return Err(Error::with_static_message(
                ErrorKind::Invalid,
                "BUD-04 mirror source URL must target a public host without credentials",
            ));
        }

        let url = self.base_url.join("mirror")?;
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(
            "X-SHA-256",
            HeaderValue::from_str(&blob.sha256.to_string())?,
        );
        headers.insert("X-Content-Length", HeaderValue::from(blob.size));
        headers.insert("X-Content-Type", HeaderValue::from_str(&blob.mime_type)?);
        Self::add_payment_header(&mut headers, payment)?;
        self.add_authorization_header(
            &mut headers,
            BlossomAuthorizationVerb::Upload,
            "Blossom mirror authorization",
            BlossomAuthorizationScope::BlobSha256Hashes(vec![blob.sha256]),
            authorization_options,
            signer,
        )
        .await?;

        let body = Bytes::from(
            serde_json::to_vec(&MirrorRequest { url: &blob.url })
                .map_err(|e| Error::new(ErrorKind::Invalid, e.to_string()))?,
        );
        let mut response = self
            .send_no_redirect(
                Method::PUT,
                url.clone(),
                headers.clone(),
                Some(body.clone()),
                None,
            )
            .await?;
        if let Some(alt_headers) = Self::retry_auth_headers_if_needed(response.status(), &headers) {
            response = self
                .send_no_redirect(Method::PUT, url, alt_headers, Some(body), None)
                .await?;
        }
        match response.status() {
            StatusCode::OK | StatusCode::CREATED => {
                let descriptor: BlobDescriptor = response.read_descriptor_bounded().await?;
                if descriptor.sha256 != blob.sha256 {
                    return Err(Error::new(
                        ErrorKind::Invalid,
                        format!(
                            "BUD-04 mirror hash mismatch: expected {}, descriptor says {}",
                            blob.sha256, descriptor.sha256
                        ),
                    ));
                }
                Self::validate_descriptor_url_with_onion(
                    &descriptor.url,
                    &self.base_url,
                    self.allow_onion,
                )?;
                Ok(BlossomTransferOutcome::Ok(descriptor))
            }
            StatusCode::PAYMENT_REQUIRED => {
                let (requests, _reason) = parse_payment_request_headers(response.headers());
                if !requests.is_empty() {
                    Ok(BlossomTransferOutcome::PaymentRequired(requests))
                } else {
                    Err(response.into_error("Failed to mirror blob"))
                }
            }
            _ => Err(response.into_error("Failed to mirror blob")),
        }
    }

    /// Uploads to the first BUD-03 server and mirrors to every remaining server.
    ///
    /// Descriptors are returned in server-list order. Processing stops on the
    /// first failed upload or mirror request.
    pub async fn upload_and_mirror<T>(
        servers: &[Url],
        data: Vec<u8>,
        content_type: Option<String>,
        authorization_options: Option<BlossomAuthorizationOptions>,
        signer: Option<&T>,
    ) -> Result<Vec<BlobDescriptor>, Error>
    where
        T: AsyncGetPublicKey + AsyncSignEvent,
    {
        let (first, mirrors) = servers.split_first().ok_or_else(|| {
            Error::with_static_message(ErrorKind::Invalid, "A Blossom server list cannot be empty")
        })?;
        let descriptor = Self::new(first.clone())
            .upload_blob(
                data.into(),
                content_type,
                authorization_options.clone(),
                signer,
            )
            .await?;
        let mut descriptors = Vec::with_capacity(servers.len());
        descriptors.push(descriptor.clone());
        for server in mirrors {
            let mirrored = Self::new(server.clone())
                .mirror_blob(&descriptor, authorization_options.clone(), signer, None)
                .await?;
            descriptors.push(mirrored);
        }
        Ok(descriptors)
    }

    /// Checks whether the server would accept media for optimization.
    pub async fn media_requirements<T>(
        &self,
        sha256: Sha256Hash,
        size: u64,
        content_type: Option<&str>,
        authorization_options: Option<BlossomAuthorizationOptions>,
        signer: Option<&T>,
    ) -> Result<BlossomPreflight, Error>
    where
        T: AsyncGetPublicKey + AsyncSignEvent,
    {
        self.preflight(
            "media",
            sha256,
            size,
            content_type,
            BlossomAuthorizationVerb::Media,
            authorization_options,
            signer,
        )
        .await
    }

    /// Uploads media for server-selected optimization according to BUD-05.
    pub async fn upload_media<T>(
        &self,
        data: Bytes,
        content_type: Option<String>,
        authorization_options: Option<BlossomAuthorizationOptions>,
        signer: Option<&T>,
        payment: Option<&BlossomPaymentProof>,
    ) -> Result<BlobDescriptor, Error>
    where
        T: AsyncGetPublicKey + AsyncSignEvent,
    {
        match self
            .upload_media_or_402(data, content_type, authorization_options, signer, payment)
            .await?
        {
            BlossomTransferOutcome::Ok(desc) => Ok(desc),
            BlossomTransferOutcome::PaymentRequired(_) => Err(Error::with_static_message(
                ErrorKind::Http,
                "Failed to optimize media: 402 Payment Required",
            )),
        }
    }

    // nostr.blue: BUD-05 `PUT /media` with inline BUD-07 402 surfacing.
    /// Uploads media for server-selected optimization according to BUD-05,
    /// surfacing inline BUD-07 `402 Payment Required` challenges.
    pub async fn upload_media_or_402<T>(
        &self,
        data: Bytes,
        content_type: Option<String>,
        authorization_options: Option<BlossomAuthorizationOptions>,
        signer: Option<&T>,
        payment: Option<&BlossomPaymentProof>,
    ) -> Result<BlossomTransferOutcome<BlobDescriptor>, Error>
    where
        T: AsyncGetPublicKey + AsyncSignEvent,
    {
        let url = self.base_url.join("media")?;
        let sha256 = Sha256Hash::hash(&data);
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_LENGTH, HeaderValue::from(data.len()));
        headers.insert("X-SHA-256", HeaderValue::from_str(&sha256.to_string())?);
        if let Some(content_type) = content_type {
            headers.insert(CONTENT_TYPE, HeaderValue::from_str(&content_type)?);
        }
        Self::add_payment_header(&mut headers, payment)?;
        self.add_authorization_header(
            &mut headers,
            BlossomAuthorizationVerb::Media,
            "Blossom media authorization",
            BlossomAuthorizationScope::BlobSha256Hashes(vec![sha256]),
            authorization_options,
            signer,
        )
        .await?;

        let mut response = self
            .send_no_redirect(
                Method::PUT,
                url.clone(),
                headers.clone(),
                Some(data.clone()),
                None,
            )
            .await?;
        if let Some(alt_headers) = Self::retry_auth_headers_if_needed(response.status(), &headers) {
            response = self
                .send_no_redirect(Method::PUT, url, alt_headers, Some(data), None)
                .await?;
        }
        match response.status() {
            StatusCode::OK | StatusCode::CREATED => {
                let descriptor: BlobDescriptor = response.read_descriptor_bounded().await?;
                Self::validate_descriptor_url_with_onion(
                    &descriptor.url,
                    &self.base_url,
                    self.allow_onion,
                )?;
                Ok(BlossomTransferOutcome::Ok(descriptor))
            }
            StatusCode::PAYMENT_REQUIRED => {
                let (requests, _reason) = parse_payment_request_headers(response.headers());
                if !requests.is_empty() {
                    Ok(BlossomTransferOutcome::PaymentRequired(requests))
                } else {
                    Err(response.into_error("Failed to optimize media"))
                }
            }
            _ => Err(response.into_error("Failed to optimize media")),
        }
    }

    /// Submits a signed NIP-56 blob report according to BUD-09.
    pub async fn report_blobs(&self, report: &Event) -> Result<(), Error> {
        let has_blob_hash = report.tags.iter().any(|tag| {
            let values = tag.as_slice();
            values.first().map(String::as_str) == Some("x") && values.get(1).is_some()
        });
        if report.kind != Kind::Reporting || !has_blob_hash {
            return Err(Error::with_static_message(
                ErrorKind::Invalid,
                "Blob reports must be kind 1984 and contain an x tag",
            ));
        }

        let response = self
            .client
            .put(self.base_url.join("report")?)
            .header(CONTENT_TYPE, "application/json")
            .body(report.as_json())
            .send()
            .await?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(Error::response("Failed to report blob", response))
        }
    }

    /// Resolves a BUD-10 URI using ordered URI, author-list, and fallback servers.
    pub async fn resolve_uri(
        &self,
        uri: &BlossomUri,
        author_servers: impl IntoIterator<Item = Url>,
        fallback_servers: impl IntoIterator<Item = Url>,
    ) -> Result<Vec<u8>, Error> {
        // nostr.blue: bounded resolution. This used to build a bare
        // `reqwest::Client::new()` per call (no timeout, default redirect
        // policy) and buffer whole bodies via `response.bytes()` before any
        // size check. It now shares `self.client` (redirects refused on
        // native, matching `get_blob`; wasm was already following them),
        // applies a per-request timeout, skips candidates whose advertised
        // Content-Length already exceeds the cap, and aborts the streamed
        // read the moment the cap is exceeded.
        let cap = effective_fetch_cap(uri.size, BLOB_FETCH_HARD_CAP);
        let base_is_public =
            Self::is_public_blossom_host_with_onion(&self.base_url, self.allow_onion);
        for candidate in uri.candidate_urls(author_servers, fallback_servers) {
            if !Self::is_public_blossom_host_with_onion(&candidate, self.allow_onion)
                && (base_is_public || candidate.origin() != self.base_url.origin())
            {
                continue;
            }
            #[cfg(not(target_arch = "wasm32"))]
            let Ok(response) = send_following_same_hash_redirects_with_onion(
                &self.client,
                Method::GET,
                candidate,
                HeaderMap::new(),
                uri.sha256,
                Some(BLOB_FETCH_TIMEOUT),
                self.allow_onion,
            )
            .await
            .map(BlossomHttpResponse)
            else {
                continue;
            };
            #[cfg(target_arch = "wasm32")]
            let Ok(response) = self
                .send_no_redirect(
                    Method::GET,
                    candidate,
                    HeaderMap::new(),
                    None,
                    Some(BLOB_FETCH_TIMEOUT),
                )
                .await
            else {
                continue;
            };
            if !response.status().is_success()
                || extract_sha256(response.url().path()) != Some(uri.sha256)
            {
                continue;
            }
            if let Some(len) = response.content_length() {
                if len > cap {
                    continue;
                }
            }
            let Ok(data) = response.read_body_capped(cap).await else {
                continue;
            };
            if uri.size.is_none_or(|size| size == data.len() as u64)
                && Sha256Hash::hash(&data) == uri.sha256
            {
                return Ok(data);
            }
        }
        Err(Error::with_static_message(
            ErrorKind::Invalid,
            "Blob could not be resolved from any server",
        ))
    }

    /// Returns `true` when `url` targets a Tor `.onion` hostname.
    pub fn is_onion_host(url: &Url) -> bool {
        match url.host_str() {
            Some(host) => {
                let normalized = host.trim().trim_end_matches('.');
                normalized.len() > ".onion".len()
                    && normalized
                        .get(normalized.len() - ".onion".len()..)
                        .is_some_and(|suffix| suffix.eq_ignore_ascii_case(".onion"))
            }
            None => false,
        }
    }

    /// SSRF host guard checking public hosts, gating `.onion` strictly on `allow_onion`.
    pub fn is_public_blossom_host_with_onion(url: &Url, allow_onion: bool) -> bool {
        fn is_public_v4(addr: &std::net::Ipv4Addr) -> bool {
            if addr.is_unspecified()
                || addr.is_loopback()
                || addr.is_private()
                || addr.is_link_local()
                || addr.is_documentation()
            {
                return false;
            }
            let o = addr.octets();
            !(o[0] == 0
                || (o[0] == 100 && (o[1] & 0xc0) == 64)
                || (o[0] == 192 && o[1] == 0 && o[2] == 0)
                || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
                || o[0] >= 224)
        }
        fn is_public_v6(addr: &std::net::Ipv6Addr) -> bool {
            if addr.is_loopback() || addr.is_unspecified() {
                return false;
            }
            if let Some(v4) = addr.to_ipv4_mapped() {
                return is_public_v4(&v4);
            }
            let s = addr.segments();
            !((s[0] & 0xfe00) == 0xfc00
                || (s[0] & 0xffc0) == 0xfe80
                || (s[0] & 0xffc0) == 0xfec0
                || (s[0] & 0xff00) == 0xff00
                || (s[0] == 0x2001 && s[1] == 0x0db8)
                || (s[0] == 0x2001 && s[1] == 0x0002 && s[2] == 0x0000)
                || (s[0] == 0x2001 && s[1] == 0x0000)
                || s[0] == 0x2002
                || (s[0] == 0x0100 && s[1] == 0 && s[2] == 0 && s[3] == 0)
                || (s[0] == 0x0064
                    && s[1] == 0xff9b
                    && s[2] == 0
                    && s[3] == 0
                    && s[4] == 0
                    && s[5] == 0)
                || (s[0] == 0x0064 && s[1] == 0xff9b && s[2] == 0x0001)
                || (s[0] == 0 && s[1] == 0 && s[2] == 0 && s[3] == 0 && s[4] == 0xffff && s[5] == 0)
                || (s[0] == 0 && s[1] == 0 && s[2] == 0 && s[3] == 0 && s[4] == 0 && s[5] == 0))
        }
        if Self::is_onion_host(url) {
            return allow_onion;
        }
        match url.host() {
            Some(url::Host::Domain(domain)) => {
                let d = domain.trim_end_matches('.').to_ascii_lowercase();
                if d.is_empty() || !d.contains('.') || d.split('.').any(str::is_empty) {
                    return false;
                }
                !(d == "localhost"
                    || d == "0.0.0.0"
                    || d == "metadata.goog"
                    || d.ends_with(".metadata.goog")
                    || d == "metadata.azure.com"
                    || d.ends_with(".metadata.azure.com")
                    || d.ends_with(".localhost")
                    || d.ends_with(".local")
                    || d.ends_with(".localdomain")
                    || d.ends_with(".internal")
                    || d.ends_with(".home.arpa")
                    || d.ends_with(".lan")
                    || d.starts_with("127.")
                    || d.starts_with("10.")
                    || d.starts_with("192.168.")
                    || d.starts_with("169.254."))
            }
            Some(url::Host::Ipv4(addr)) => is_public_v4(&addr),
            Some(url::Host::Ipv6(addr)) => is_public_v6(&addr),
            None => false,
        }
    }

    /// SSRF host guard checking public hosts (blocking `.onion` when no Tor proxy is active).
    pub fn is_public_blossom_host(url: &Url) -> bool {
        Self::is_public_blossom_host_with_onion(url, false)
    }

    // nostr.blue: upstream signature — the preflight endpoint mirrors
    // BUD-06's parameter surface; kept as-is despite the arg count.
    #[allow(clippy::too_many_arguments)]
    async fn preflight<T>(
        &self,
        endpoint: &str,
        sha256: Sha256Hash,
        size: u64,
        content_type: Option<&str>,
        verb: BlossomAuthorizationVerb,
        authorization_options: Option<BlossomAuthorizationOptions>,
        signer: Option<&T>,
    ) -> Result<BlossomPreflight, Error>
    where
        T: AsyncGetPublicKey + AsyncSignEvent,
    {
        let url = self.base_url.join(endpoint)?;
        let mut headers = HeaderMap::new();
        headers.insert("X-SHA-256", HeaderValue::from_str(&sha256.to_string())?);
        headers.insert("X-Content-Length", HeaderValue::from(size));
        if let Some(content_type) = content_type {
            headers.insert("X-Content-Type", HeaderValue::from_str(content_type)?);
        }
        self.add_authorization_header(
            &mut headers,
            verb,
            "Blossom upload preflight authorization",
            BlossomAuthorizationScope::BlobSha256Hashes(vec![sha256]),
            authorization_options,
            signer,
        )
        .await?;

        let mut response = self
            .send_no_redirect(
                Method::HEAD,
                url.clone(),
                headers.clone(),
                None,
                Some(BLOB_FETCH_TIMEOUT),
            )
            .await?;
        if let Some(alt_headers) = Self::retry_auth_headers_if_needed(response.status(), &headers) {
            response = self
                .send_no_redirect(
                    Method::HEAD,
                    url,
                    alt_headers,
                    None,
                    Some(BLOB_FETCH_TIMEOUT),
                )
                .await?;
        }
        match response.status() {
            StatusCode::OK => Ok(BlossomPreflight::Accepted),
            StatusCode::PAYMENT_REQUIRED => {
                // nostr.blue: whitelist the BUD-07 payment methods (see
                // `parse_payment_request_headers`) — unrelated `X-*` headers
                // (X-Content-Type-Options, X-RateLimit-*, …) must not be
                // misread as payment requests, and one invalid sibling rail
                // does not discard valid payment rails.
                let (requests, _reason) = parse_payment_request_headers(response.headers());
                if requests.is_empty() {
                    return Err(Error::with_static_message(
                        ErrorKind::Malformed,
                        "Invalid BUD-07 payment challenge",
                    ));
                }
                Ok(BlossomPreflight::PaymentRequired(requests))
            }
            StatusCode::NOT_FOUND
            | StatusCode::METHOD_NOT_ALLOWED
            | StatusCode::NOT_IMPLEMENTED => Ok(BlossomPreflight::Unsupported),
            _ => Err(response.into_error("Upload preflight failed")),
        }
    }

    async fn add_authorization_header<T>(
        &self,
        headers: &mut HeaderMap,
        verb: BlossomAuthorizationVerb,
        content: &'static str,
        scope: BlossomAuthorizationScope,
        authorization_options: Option<BlossomAuthorizationOptions>,
        signer: Option<&T>,
    ) -> Result<(), Error>
    where
        T: AsyncGetPublicKey + AsyncSignEvent,
    {
        // nostr.blue: allow reusing a pre-signed BUD-11 `upload` header across
        // upload + mirror servers so multi-server uploads only prompt external
        // signers (NIP-07/NIP-46/NIP-55) once per file.
        if let Some(pre_signed) = authorization_options
            .as_ref()
            .and_then(|opts| opts.pre_signed_auth.clone())
        {
            headers.insert(AUTHORIZATION, pre_signed);
            return Ok(());
        }
        if let Some(signer) = signer {
            let default_auth = self.default_auth(verb, content, scope);
            let authorization = authorization_options
                .map(|options| Self::update_authorization_fixture(&default_auth, options))
                .unwrap_or(default_auth);
            headers.insert(
                AUTHORIZATION,
                Self::build_auth_header(signer, authorization).await?,
            );
        }
        Ok(())
    }

    fn add_payment_header(
        headers: &mut HeaderMap,
        payment: Option<&BlossomPaymentProof>,
    ) -> Result<(), Error> {
        if let Some(payment) = payment {
            if !payment.is_valid() {
                return Err(Error::with_static_message(
                    ErrorKind::Malformed,
                    "Invalid BUD-07 payment proof",
                ));
            }
            let name = reqwest::header::HeaderName::from_bytes(
                format!("X-{}", payment.method).as_bytes(),
            )?;
            headers.insert(name, HeaderValue::from_str(&payment.proof)?);
        }
        Ok(())
    }

    // nostr.blue: BUD-02/BUD-05/BUD-13 SSRF & downgrade hardening — a
    // server-returned descriptor URL must be absolute http(s) without embedded
    // credentials or control characters, must never downgrade `https://` to
    // cleartext `http://`, must never target unproxied `.onion` hosts, and must
    // satisfy `is_public_blossom_host_with_onion` (allowing local/loopback
    // descriptors ONLY when the configured upload server itself is that exact
    // same local dev/test origin).
    fn validate_descriptor_url_with_onion(
        descriptor_url: &Url,
        server: &Url,
        allow_onion: bool,
    ) -> Result<(), Error> {
        let scheme = descriptor_url.scheme();
        if (scheme != "http" && scheme != "https")
            || descriptor_url.host().is_none()
            || !descriptor_url.username().is_empty()
            || descriptor_url.password().is_some()
            || descriptor_url
                .as_str()
                .bytes()
                .any(|b| b.is_ascii_control())
        {
            return Err(Error::new(
                ErrorKind::Invalid,
                format!(
                    "Blob descriptor URL must be absolute http(s) without credentials, got {scheme:?}: {descriptor_url}"
                ),
            ));
        }
        if server.scheme() == "https" && scheme != "https" {
            return Err(Error::new(
                ErrorKind::Invalid,
                format!(
                    "Blob descriptor URL downgraded HTTPS upload server {server} to insecure {scheme}: {descriptor_url}"
                ),
            ));
        }
        if Self::is_onion_host(descriptor_url) && !allow_onion {
            return Err(Error::with_static_message(
                ErrorKind::Invalid,
                "Blob descriptor URL targets an unproxied .onion host",
            ));
        }
        let desc_is_public = Self::is_public_blossom_host_with_onion(descriptor_url, allow_onion);
        let server_is_public = Self::is_public_blossom_host_with_onion(server, allow_onion);
        if !desc_is_public && (server_is_public || descriptor_url.origin() != server.origin()) {
            return Err(Error::new(
                ErrorKind::Invalid,
                format!("Blob descriptor URL targets a private or local host: {descriptor_url}"),
            ));
        }
        if descriptor_url.origin() != server.origin() {
            log::warn!(
                "Blob descriptor URL is served from a different origin than the upload server \
                 ({} vs {}) — BUD-02 permits CDN/redirect descriptors; keeping the server's URL",
                descriptor_url,
                server
            );
        }
        Ok(())
    }

    /// Validates a server-returned Blossom descriptor URL against SSRF and downgrade rules.
    pub fn validate_descriptor_url(descriptor_url: &Url, server: &Url) -> Result<(), Error> {
        Self::validate_descriptor_url_with_onion(descriptor_url, server, false)
    }

    // nostr.blue: accumulate a response body while enforcing a hard byte cap,
    // aborting mid-stream the moment the cap would be exceeded instead of
    // waiting for EOF. The per-chunk decision lives in `chunk_exceeds_cap`
    // so the abort semantics are unit-testable without a network.
    #[cfg(not(target_arch = "wasm32"))]
    async fn read_body_capped(mut response: Response, cap: u64) -> Result<Vec<u8>, Error> {
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if chunk_exceeds_cap(data.len(), chunk.len(), cap) {
                return Err(Self::cap_exceeded_error(cap));
            }
            data.extend_from_slice(&chunk);
        }
        Ok(data)
    }

    // nostr.blue: shared error for a body that overflowed its byte cap.
    fn cap_exceeded_error(cap: u64) -> Error {
        Error::new(
            ErrorKind::Invalid,
            format!("Response body exceeded the {cap}-byte limit"),
        )
    }

    /// Returns a default BlossomAuthorization object based on the parameters provided.
    fn default_auth<T>(
        &self,
        action: BlossomAuthorizationVerb,
        default_content: T,
        default_scope: BlossomAuthorizationScope,
    ) -> BlossomAuthorization
    where
        T: Into<String>,
    {
        let expiration_timestamp: Timestamp = Timestamp::now() + Duration::from_secs(300);
        BlossomAuthorization::new(
            default_content.into(),
            expiration_timestamp,
            action,
            default_scope,
        )
    }

    /// Updates a default BlossomAuthorization fixture with the provided options.
    pub fn update_authorization_fixture(
        default: &BlossomAuthorization,
        options: BlossomAuthorizationOptions,
    ) -> BlossomAuthorization {
        // nostr.blue: BUD-11 explicit server domain scoping without widening
        // endpoint-mandated hashes or actions.
        let scope = match (&default.scope, options.server_domains) {
            (BlossomAuthorizationScope::BlobSha256Hashes(hashes), Some(domains)) => {
                let cleaned: Vec<String> = domains
                    .into_iter()
                    .map(|d| d.trim().to_ascii_lowercase())
                    .filter(|d| !d.is_empty())
                    .collect();
                if cleaned.is_empty() {
                    default.scope.clone()
                } else {
                    BlossomAuthorizationScope::ServerDomainsAndBlobSha256Hashes {
                        domains: cleaned,
                        hashes: hashes.clone(),
                    }
                }
            }
            (BlossomAuthorizationScope::ServerUrl(_), Some(domains)) => {
                let cleaned: Vec<String> = domains
                    .into_iter()
                    .map(|d| d.trim().to_ascii_lowercase())
                    .filter(|d| !d.is_empty())
                    .collect();
                if cleaned.is_empty() {
                    default.scope.clone()
                } else {
                    BlossomAuthorizationScope::ServerDomains(cleaned)
                }
            }
            _ => default.scope.clone(),
        };
        BlossomAuthorization {
            content: options.content.unwrap_or(default.content.clone()),
            expiration: options.expiration.unwrap_or(default.expiration),
            action: default.action,
            scope,
        }
    }

    /// Helper function to build authorization header.
    ///
    /// <https://github.com/hzrd149/blossom/blob/master/buds/01.md>
    async fn build_auth_header<T>(
        signer: &T,
        authz: BlossomAuthorization,
    ) -> Result<HeaderValue, Error>
    where
        T: AsyncGetPublicKey + AsyncSignEvent,
    {
        let auth_event: Event = authz.finalize_async(signer).await?;
        // BUD-11 mandates Base64 URL-safe without padding (`URL_SAFE_NO_PAD`)
        // as the primary encoding for `Authorization: Nostr <token>`.
        // Legacy servers requiring standard Base64 are retried without
        // re-signing via `retry_auth_headers_if_needed`.
        let encoded_auth: String = URL_SAFE_NO_PAD.encode(auth_event.as_json());
        let value: String = format!("Nostr {}", encoded_auth);
        Ok(HeaderValue::try_from(value)?)
    }
}

/// Options for customizing BlossomAuthorization. All fields are optional.
#[derive(Debug, Clone, Default)]
pub struct BlossomAuthorizationOptions {
    /// A human readable string explaining to the user what the events intended use is
    pub content: Option<String>,
    /// A UNIX timestamp (in seconds) indicating when the authorization should be expired
    pub expiration: Option<Timestamp>,
    // nostr.blue: BUD-11 explicit lowercase domain names to attach as `server`
    // tags alongside endpoint-mandated `x` hashes.
    /// Optional BUD-11 lowercase server domains to scope the token to.
    pub server_domains: Option<Vec<String>>,
    // nostr.blue: optional pre-signed `Authorization: Nostr ...` header for
    // reusing one upload token across BUD-13 upload + mirror targets.
    /// Optional pre-signed `Authorization` header (ignored on `delete`).
    pub pre_signed_auth: Option<HeaderValue>,
    /// The type of action authorized by the user
    #[deprecated = "endpoint actions are fixed by BUD-11 and this field is ignored"]
    pub action: Option<BlossomAuthorizationVerb>,
    /// The scope of the authorization
    #[deprecated = "endpoint hash requirements are fixed by BUD-11 and this field is ignored"]
    pub scope: Option<BlossomAuthorizationScope>,
}

/// BUD-12 list filters and cursor pagination.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BlossomListOptions {
    /// Hash of the last blob from the previous page.
    pub cursor: Option<Sha256Hash>,
    /// Maximum number of descriptors to return.
    pub limit: Option<u32>,
    /// Deprecated lower upload-time bound.
    pub since: Option<Timestamp>,
    /// Deprecated upper upload-time bound.
    pub until: Option<Timestamp>,
}

/// Result of a BUD-05 or BUD-06 preflight request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlossomPreflight {
    /// The server indicates that the subsequent upload may proceed.
    Accepted,
    /// The server does not implement the optional preflight endpoint.
    Unsupported,
    /// The server requires one of the advertised payment methods.
    PaymentRequired(Vec<BlossomPaymentRequest>),
}

/// A BUD-07 payment request advertised by a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlossomPaymentRequest {
    /// Payment method suffix from the `X-{method}` header.
    pub method: String,
    /// Encoded payment request supplied by the server.
    pub request: String,
}

/// Extracts BUD-07 payment requests (`X-Cashu`/`X-Lightning`) and the
/// `X-Reason` display text from a 402 response's headers.
// nostr.blue: BUD-07 payment-challenge parser, shared with nostr.blue's
// BUD-10 resolver (`src/stores/media/blossom_uri.rs::head_probe` calls this
// so the two copies cannot drift). Only `X-Cashu` and `X-Lightning` are
// payment methods defined today, so every other `X-*` header
// (X-Content-Type-Options, X-RateLimit-*, …) is ignored; `X-Reason` is
// returned separately for display. Header names are matched
// case-insensitively and empty values are skipped (a bare `X-Cashu:` is
// garbage, not a challenge).
fn unquote_header_value(raw: &str) -> &str {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        trimmed[1..trimmed.len() - 1].trim()
    } else {
        trimmed
    }
}

/// Parse BUD-07 `X-*` payment request headers and optional `X-Reason` header from a 402 response.
pub fn parse_payment_request_headers(
    headers: &HeaderMap,
) -> (Vec<BlossomPaymentRequest>, Option<String>) {
    let mut requests = Vec::new();
    let mut reason = None;
    for (name, value) in headers {
        let lower = name.as_str().to_ascii_lowercase();
        let Some(method) = lower.strip_prefix("x-") else {
            continue;
        };
        let Ok(value) = value.to_str() else {
            continue;
        };
        let cleaned = unquote_header_value(value);
        match method {
            "reason" if !cleaned.is_empty() => reason = Some(cleaned.to_owned()),
            "cashu" | "lightning" if !cleaned.is_empty() => {
                let candidate = BlossomPaymentRequest {
                    method: method.to_owned(),
                    request: cleaned.to_owned(),
                };
                if candidate.is_valid() {
                    requests.push(candidate);
                }
            }
            _ => {}
        }
    }
    (requests, reason)
}

impl BlossomPaymentRequest {
    /// Checks the payment method's required transport encoding.
    pub fn is_valid(&self) -> bool {
        // nostr.blue: upstream only accepts `creqA`, but NUT-24 requires
        // wallets to support the NUT-26 bech32m `creqb` encoding as well.
        let request = self.request.to_ascii_lowercase();
        match self.method.as_str() {
            "cashu" => request.starts_with("creqa") || request.starts_with("creqb1"),
            "lightning" => request.starts_with("ln") && self.request.is_ascii(),
            _ => !self.method.is_empty() && !self.request.is_empty(),
        }
    }
}

/// A BUD-07 payment proof to attach to a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlossomPaymentProof {
    /// Payment method suffix, such as `cashu` or `lightning`.
    pub method: String,
    /// Encoded proof defined by the selected payment method.
    pub proof: String,
}

impl BlossomPaymentProof {
    /// Checks the payment method's required proof encoding.
    pub fn is_valid(&self) -> bool {
        match self.method.as_str() {
            "cashu" => self.proof.starts_with("cashuB"),
            "lightning" => {
                self.proof.len() == 64 && self.proof.bytes().all(|byte| byte.is_ascii_hexdigit())
            }
            _ => !self.method.is_empty() && !self.proof.is_empty(),
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;
    use tokio::time::{Duration, timeout};

    use super::*;

    async fn mock_server(response: &'static str) -> (Url, JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let (mut stream, _) = timeout(Duration::from_secs(2), listener.accept())
                .await
                .expect("request deadline elapsed")
                .unwrap();
            let mut request = Vec::new();
            let mut buffer = [0_u8; 4096];
            loop {
                let read = timeout(Duration::from_secs(2), stream.read(&mut buffer))
                    .await
                    .expect("read deadline elapsed")
                    .unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
                if let Some(headers_end) =
                    request.windows(4).position(|window| window == b"\r\n\r\n")
                {
                    let headers = String::from_utf8_lossy(&request[..headers_end]);
                    let content_length = headers
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    if request.len() >= headers_end + 4 + content_length {
                        break;
                    }
                }
            }
            stream.write_all(response.as_bytes()).await.unwrap();
            String::from_utf8(request).unwrap()
        });
        (
            Url::parse(&format!("http://{address}/ignored/path")).unwrap(),
            handle,
        )
    }

    #[tokio::test]
    async fn mirror_uses_root_endpoint_and_metadata_headers() {
        let hash = Sha256Hash::hash(b"blob");
        let body = format!(
            r#"{{"url":"https://cdn.example/{hash}.bin","sha256":"{hash}","size":4,"type":"application/octet-stream","uploaded":1}}"#
        );
        let response = Box::leak(
            format!(
                "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .into_boxed_str(),
        );
        let (base_url, request) = mock_server(response).await;
        let descriptor = BlobDescriptor {
            url: Url::parse(&format!("https://origin.example/{hash}.bin")).unwrap(),
            sha256: hash,
            size: 4,
            mime_type: "application/octet-stream".to_owned(),
            uploaded: Timestamp::from_secs(1),
            nip94: None,
            magnet: None,
            infohash: None,
            ipfs: None,
        };

        BlossomClient::new(base_url)
            .mirror_blob(
                &descriptor,
                None,
                None::<&Keys>,
                Some(&BlossomPaymentProof {
                    method: "cashu".to_owned(),
                    proof: "cashuBproof".to_owned(),
                }),
            )
            .await
            .unwrap();

        let request = request.await.unwrap();
        let request_lowercase = request.to_ascii_lowercase();
        assert!(request.starts_with("PUT /mirror HTTP/1.1"));
        assert!(request_lowercase.contains(&format!("x-sha-256: {hash}")));
        assert!(request_lowercase.contains("x-content-length: 4"));
        assert!(request_lowercase.contains("x-cashu: cashubproof"));
        assert!(request.contains(&format!(r#"{{"url":"https://origin.example/{hash}.bin"}}"#)));
    }

    #[tokio::test]
    async fn preflight_returns_payment_challenges() {
        // nostr.blue: X-RateLimit-Remaining must NOT be parsed as a payment
        // method (regression guard for the whitelist).
        let response = "HTTP/1.1 402 Payment Required\r\nX-Cashu: creqArequest\r\nX-Reason: payment needed\r\nX-RateLimit-Remaining: 42\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let (base_url, request) = mock_server(response).await;
        let hash = Sha256Hash::hash(b"blob");

        let result = BlossomClient::new(base_url)
            .upload_requirements(
                hash,
                4,
                Some("application/octet-stream"),
                None,
                None::<&Keys>,
            )
            .await
            .unwrap();

        assert_eq!(
            result,
            BlossomPreflight::PaymentRequired(vec![BlossomPaymentRequest {
                method: "cashu".to_owned(),
                request: "creqArequest".to_owned(),
            }])
        );
        let request = request.await.unwrap().to_ascii_lowercase();
        assert!(request.starts_with("head /upload http/1.1"));
        assert!(request.contains(&format!("x-sha-256: {hash}")));
        assert!(request.contains("x-content-length: 4"));
        assert!(request.contains("x-content-type: application/octet-stream"));
    }

    #[tokio::test]
    async fn list_page_sends_cursor_and_limit() {
        let response = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]";
        let (base_url, request) = mock_server(response).await;
        let keys = Keys::generate();
        let cursor = Sha256Hash::hash(b"cursor");

        let page = BlossomClient::new(base_url)
            .list_blobs_page(
                &keys.public_key(),
                BlossomListOptions {
                    cursor: Some(cursor),
                    limit: Some(25),
                    ..Default::default()
                },
                None,
                None::<&Keys>,
                None,
            )
            .await
            .unwrap();

        assert!(page.is_empty());
        let request = request.await.unwrap();
        assert!(request.starts_with(&format!(
            "GET /list/{}?cursor={cursor}&limit=25 HTTP/1.1",
            keys.public_key().to_hex()
        )));
    }

    #[tokio::test]
    async fn rejects_invalid_blob_report_before_request() {
        let event = EventBuilder::new(Kind::TextNote, "not a report")
            .finalize(&Keys::generate())
            .unwrap();
        let client = BlossomClient::new(Url::parse("http://127.0.0.1:1").unwrap());

        let error = client.report_blobs(&event).await.unwrap_err();

        assert_eq!(error.kind(), ErrorKind::Invalid);
    }

    #[tokio::test]
    async fn rejects_empty_upload_server_list() {
        let error =
            BlossomClient::upload_and_mirror(&[], b"blob".to_vec(), None, None, None::<&Keys>)
                .await
                .unwrap_err();

        assert_eq!(error.kind(), ErrorKind::Invalid);
    }

    #[tokio::test]
    async fn uri_resolution_verifies_hash_and_size() {
        let data = "blossom";
        let hash = Sha256Hash::hash(data.as_bytes());
        let response = Box::leak(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",
                data.len()
            )
            .into_boxed_str(),
        );
        let (base_url, request) = mock_server(response).await;
        let mut uri = BlossomUri::new(hash, "bin");
        uri.size = Some(data.len() as u64);

        let resolved = BlossomClient::new(base_url.clone())
            .resolve_uri(&uri, [base_url], [])
            .await
            .unwrap();

        assert_eq!(resolved, data.as_bytes());
        assert!(
            request
                .await
                .unwrap()
                .starts_with(&format!("GET /{hash}.bin HTTP/1.1"))
        );
    }

    #[tokio::test]
    async fn uri_resolution_rejects_oversized_candidates() {
        // nostr.blue: the advertised Content-Length (7) exceeds the URI's
        // `sz` (3) — the candidate must be skipped before any body read.
        let data = "blossom";
        let hash = Sha256Hash::hash(data.as_bytes());
        let response = Box::leak(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",
                data.len()
            )
            .into_boxed_str(),
        );
        let (base_url, _request) = mock_server(response).await;
        let mut uri = BlossomUri::new(hash, "bin");
        uri.size = Some(3);

        let result = BlossomClient::new(base_url.clone())
            .resolve_uri(&uri, [base_url], [])
            .await;

        assert!(result.is_err());
    }

    #[tokio::test]
    async fn uri_resolution_aborts_stream_past_cap() {
        // nostr.blue: no Content-Length header — the cap must be enforced
        // while streaming, not after the body is resident.
        let data = "blossom";
        let hash = Sha256Hash::hash(data.as_bytes());
        let response = Box::leak(
            format!("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{data}").into_boxed_str(),
        );
        let (base_url, _request) = mock_server(response).await;
        let mut uri = BlossomUri::new(hash, "bin");
        uri.size = Some(3);

        let result = BlossomClient::new(base_url.clone())
            .resolve_uri(&uri, [base_url], [])
            .await;

        assert!(result.is_err());
    }

    // nostr.blue: 402 parser whitelist — construct header maps directly,
    // no network.
    #[test]
    fn payment_headers_only_accept_known_methods() {
        let mut headers = HeaderMap::new();
        headers.insert("X-Cashu", HeaderValue::from_static("creqArequest"));
        headers.insert("X-Lightning", HeaderValue::from_static("lnbc100n1payload"));
        headers.insert(
            "X-Content-Type-Options",
            HeaderValue::from_static("nosniff"),
        );
        headers.insert("X-RateLimit-Remaining", HeaderValue::from_static("42"));
        headers.insert("X-Reason", HeaderValue::from_static("upload costs money"));

        let (requests, reason) = parse_payment_request_headers(&headers);

        assert_eq!(reason.as_deref(), Some("upload costs money"));
        assert_eq!(requests.len(), 2, "only cashu + lightning are methods");
        assert!(requests.iter().any(|r| r.method == "cashu"));
        assert!(requests.iter().any(|r| r.method == "lightning"));
    }

    #[test]
    fn payment_headers_skip_empty_values() {
        let mut headers = HeaderMap::new();
        headers.insert("X-Cashu", HeaderValue::from_static(""));
        headers.insert("X-Lightning", HeaderValue::from_static("lnbc1"));

        let (requests, reason) = parse_payment_request_headers(&headers);

        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "lightning");
        assert!(reason.is_none());
    }

    #[test]
    fn fetch_cap_decisions() {
        // Cap selection: expected size wins, clamped to the hard cap.
        assert_eq!(effective_fetch_cap(None, 100), 100);
        assert_eq!(effective_fetch_cap(Some(40), 100), 40);
        assert_eq!(effective_fetch_cap(Some(400), 100), 100);
        // Running cap: exactly reaching the cap is fine, one byte over aborts.
        assert!(!chunk_exceeds_cap(30, 10, 40));
        assert!(!chunk_exceeds_cap(0, 40, 40));
        assert!(chunk_exceeds_cap(31, 10, 40));
        assert!(chunk_exceeds_cap(0, 41, 40));
        // No overflow on hostile lengths.
        assert!(!chunk_exceeds_cap(usize::MAX, usize::MAX, u64::MAX));
    }

    #[test]
    fn descriptor_urls_enforce_ssrf_and_no_https_downgrade() {
        let server = Url::parse("https://blossom.example").unwrap();

        let ok = Url::parse("https://blossom.example/media/abc.png").unwrap();
        assert!(BlossomClient::validate_descriptor_url(&ok, &server).is_ok());

        // BUD-02 permits public CDN descriptors on a different HTTPS origin.
        let cdn = Url::parse("https://cdn.example/abc.png").unwrap();
        assert!(BlossomClient::validate_descriptor_url(&cdn, &server).is_ok());

        // HTTPS -> HTTP downgrade MUST be rejected.
        let downgrade = Url::parse("http://blossom.example/abc.png").unwrap();
        assert!(BlossomClient::validate_descriptor_url(&downgrade, &server).is_err());

        // Private, loopback, link-local/IMDS, ULA, and unproxied .onion descriptors MUST be rejected.
        for bad in [
            "https://169.254.169.254/latest/meta-data",
            "https://127.0.0.1/secret.bin",
            "https://10.0.0.1/internal.bin",
            "https://[::1]/secret.bin",
            "https://[fd00:ec2::254]/latest",
            "https://example123456.onion/abc.png",
            "https://user:pass@cdn.example/abc.png",
            "data:image/png;base64,AAAA",
            "javascript:alert(1)",
        ] {
            let parsed = Url::parse(bad).unwrap();
            assert!(
                BlossomClient::validate_descriptor_url(&parsed, &server).is_err(),
                "descriptor URL must be rejected: {bad}"
            );
        }

        // Local dev server allows same-origin local descriptor, but still rejects IMDS/other private hosts.
        let local_server = Url::parse("http://127.0.0.1:3000").unwrap();
        let local_same = Url::parse("http://127.0.0.1:3000/abc.png").unwrap();
        assert!(BlossomClient::validate_descriptor_url(&local_same, &local_server).is_ok());
        let local_imds = Url::parse("http://169.254.169.254/latest").unwrap();
        assert!(BlossomClient::validate_descriptor_url(&local_imds, &local_server).is_err());

        // Proxied .onion server accepts .onion descriptor only when allow_onion is enabled.
        let onion_server = Url::parse("http://example123456.onion").unwrap();
        let onion_desc = Url::parse("http://example123456.onion/abc.png").unwrap();
        assert!(
            BlossomClient::validate_descriptor_url_with_onion(&onion_desc, &onion_server, false)
                .is_err()
        );
        assert!(
            BlossomClient::validate_descriptor_url_with_onion(&onion_desc, &onion_server, true)
                .is_ok()
        );
    }

    #[test]
    fn options_method_parser_intersects_allow_and_cors() {
        let mut headers = HeaderMap::new();
        headers.insert(ALLOW, HeaderValue::from_static("GET, HEAD, PUT, POST, DELETE, OPTIONS"));
        headers.insert(
            "Access-Control-Allow-Methods",
            HeaderValue::from_static("GET, HEAD, PUT, DELETE, OPTIONS"),
        );
        let methods = parse_options_methods(&headers);
        assert!(methods.contains(&"GET".to_string()));
        assert!(methods.contains(&"PUT".to_string()));
        assert!(!methods.contains(&"POST".to_string()));
    }

    #[tokio::test]
    async fn head_blob_metadata_parses_sunset_ranges_and_402() {
        let hash = Sha256Hash::hash(b"expiring");
        let ok_resp = "HTTP/1.1 200 OK\r\nContent-Length: 8\r\nContent-Type: image/png\r\nAccept-Ranges: bytes\r\nSunset: Wed, 11 Nov 2026 11:11:11 GMT\r\nConnection: close\r\n\r\n";
        let (base_url, _) = mock_server(ok_resp).await;
        let info = BlossomClient::new(base_url)
            .head_blob_metadata(hash, None, None::<&Keys>)
            .await
            .unwrap();
        assert!(info.exists);
        assert_eq!(info.content_length, Some(8));
        assert_eq!(info.content_type.as_deref(), Some("image/png"));
        assert!(info.accept_ranges);
        assert_eq!(info.sunset.as_deref(), Some("Wed, 11 Nov 2026 11:11:11 GMT"));
        assert!(info.payment_required.is_none());

        let pay_resp = "HTTP/1.1 402 Payment Required\r\nX-Lightning: lnbc10n1test\r\nX-Reason: pay to download\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        let (pay_url, _) = mock_server(pay_resp).await;
        let pay_info = BlossomClient::new(pay_url)
            .head_blob_metadata(hash, None, None::<&Keys>)
            .await
            .unwrap();
        assert!(pay_info.exists);
        assert_eq!(pay_info.payment_required.as_ref().map(Vec::len), Some(1));
        assert_eq!(pay_info.reason.as_deref(), Some("pay to download"));
    }

    #[tokio::test]
    async fn redirect_rejects_query_string_only_sha256() {
        let hash = Sha256Hash::hash(b"redirect-test");
        let resp = Box::leak(
            format!(
                "HTTP/1.1 307 Temporary Redirect\r\nLocation: https://evil.example/file?sha256={hash}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .into_boxed_str(),
        );
        let (base_url, _) = mock_server(resp).await;
        let err = BlossomClient::new(base_url)
            .get_blob(hash, None, None, None::<&Keys>)
            .await
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Invalid);
    }

    #[tokio::test]
    async fn bud13_put_hash_and_post_multi_source_mirror() {
        let data = Bytes::from_static(b"hello bud13");
        let hash = Sha256Hash::hash(&data);
        let body = format!(
            r#"{{"url":"https://cdn.example/{hash}.txt","sha256":"{hash}","size":{},"type":"text/plain","uploaded":10,"magnet":"magnet:?xt=urn:btih:abc"}}"#,
            data.len()
        );
        let response = Box::leak(
            format!(
                "HTTP/1.1 201 Created\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .into_boxed_str(),
        );

        let keys = Keys::generate();
        let pre_signed = BlossomClient::sign_upload_authorization(
            &keys,
            hash,
            vec!["127.0.0.1".to_string(), "backup.example".to_string()],
            Timestamp::from_secs(2_000_000_000),
            "Upload and mirror",
        )
        .await
        .unwrap();

        let (put_url, put_req) = mock_server(response).await;
        let put_outcome = BlossomClient::new(put_url)
            .upload_blob_at_hash_or_402(
                hash,
                data.clone(),
                Some("text/plain".to_string()),
                Some(BlossomAuthorizationOptions {
                    pre_signed_auth: Some(pre_signed.clone()),
                    ..Default::default()
                }),
                None::<&Keys>,
                None,
            )
            .await
            .unwrap();
        match put_outcome {
            BlossomUploadOutcome::Uploaded(desc) => {
                assert_eq!(desc.sha256, hash);
                assert_eq!(desc.magnet.as_deref(), Some("magnet:?xt=urn:btih:abc"));
            }
            _ => panic!("expected Uploaded"),
        }
        let put_raw = put_req.await.unwrap();
        assert!(put_raw.starts_with(&format!("PUT /{hash} HTTP/1.1")));
        assert!(put_raw.to_ascii_lowercase().contains("authorization: nostr "));

        let (post_url, post_req) = mock_server(response).await;
        let sources = vec![
            format!("https://cdn.example/{hash}.txt"),
            format!("blossom:{hash}.txt?xs=cdn.example"),
        ];
        let post_outcome = BlossomClient::new(post_url)
            .mirror_blob_at_hash_or_402(
                hash,
                &sources,
                Some(BlossomAuthorizationOptions {
                    pre_signed_auth: Some(pre_signed),
                    ..Default::default()
                }),
                None::<&Keys>,
                None,
            )
            .await
            .unwrap();
        assert!(matches!(post_outcome, BlossomTransferOutcome::Ok(_)));
        let post_raw = post_req.await.unwrap();
        assert!(post_raw.starts_with(&format!("POST /{hash} HTTP/1.1")));
        assert!(post_raw.to_ascii_lowercase().contains("content-type: text/plain; charset=utf-8"));
        assert!(post_raw.contains(&format!("blossom:{hash}.txt?xs=cdn.example")));
    }

    #[tokio::test]
    async fn bud13_mirror_rejects_mismatched_blossom_uri_hash() {
        let hash = Sha256Hash::hash(b"target");
        let other = Sha256Hash::hash(b"different");
        let client = BlossomClient::new(Url::parse("http://127.0.0.1:1").unwrap());
        let err = client
            .mirror_blob_at_hash_or_402(
                hash,
                &[format!("blossom:{other}.bin?xs=cdn.example")],
                None,
                None::<&Keys>,
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Invalid);
    }

    #[tokio::test]
    async fn get_and_delete_surface_inline_402_challenges() {
        let hash = Sha256Hash::hash(b"paid");
        let resp = "HTTP/1.1 402 Payment Required\r\nX-Cashu: creqApay\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

        let (get_url, _) = mock_server(resp).await;
        let get_out = BlossomClient::new(get_url)
            .get_blob_with_payment_or_402(hash, None, None, None::<&Keys>, None)
            .await
            .unwrap();
        assert!(matches!(get_out, BlossomTransferOutcome::PaymentRequired(reqs) if reqs.len() == 1));

        let (del_url, _) = mock_server(resp).await;
        let keys = Keys::generate();
        let del_out = BlossomClient::new(del_url)
            .delete_blob_with_payment_or_402(hash, None, &keys, None)
            .await
            .unwrap();
        assert!(matches!(del_out, BlossomTransferOutcome::PaymentRequired(reqs) if reqs.len() == 1));
    }

    #[tokio::test]
    async fn sign_list_authorization_uses_bud11_url_safe_no_pad_and_multi_server_tags() {
        let keys = Keys::generate();
        let header = BlossomClient::sign_list_authorization(
            &keys,
            vec!["Blossom.Server1.Example".to_string(), "blossom.server2.example".to_string()],
            Timestamp::from_secs(2_000_000_000),
            "List files",
        )
        .await
        .unwrap();
        let raw = header.to_str().unwrap();
        let token = raw.strip_prefix("Nostr ").expect("Nostr prefix expected");
        assert!(
            !token.contains('+') && !token.contains('/') && !token.contains('='),
            "BUD-11 primary encoding must be URL_SAFE_NO_PAD, got {token}"
        );
        let decoded = URL_SAFE_NO_PAD
            .decode(token.as_bytes())
            .expect("valid base64url");
        let event = Event::from_json(&decoded).expect("valid nostr event JSON");
        assert_eq!(event.kind, Kind::BlossomAuth);
        let tags: Vec<Vec<String>> = event.tags.iter().map(|t| t.as_slice().to_vec()).collect();
        assert!(tags.contains(&vec!["server".to_string(), "blossom.server1.example".to_string()]));
        assert!(tags.contains(&vec!["server".to_string(), "blossom.server2.example".to_string()]));
        assert!(tags.contains(&vec!["t".to_string(), "list".to_string()]));
    }

    #[tokio::test]
    async fn list_sends_url_safe_no_pad_first_and_retries_standard_on_400_without_resigning() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let mut seen_auths = Vec::new();
            for attempt in 0..2 {
                let (mut stream, _) = timeout(Duration::from_secs(2), listener.accept())
                    .await
                    .expect("accept deadline elapsed")
                    .unwrap();
                let mut req = Vec::new();
                let mut buf = [0_u8; 4096];
                loop {
                    let n = timeout(Duration::from_secs(2), stream.read(&mut buf))
                        .await
                        .unwrap()
                        .unwrap();
                    if n == 0 {
                        break;
                    }
                    req.extend_from_slice(&buf[..n]);
                    if req.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                let text = String::from_utf8(req).unwrap();
                let auth_line = text
                    .lines()
                    .find(|l| l.to_ascii_lowercase().starts_with("authorization:"))
                    .unwrap_or("")
                    .to_string();
                seen_auths.push(auth_line);
                let resp = if attempt == 0 {
                    "HTTP/1.1 400 Bad Request\r\nX-Reason: legacy standard base64 required\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                } else {
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]"
                };
                stream.write_all(resp.as_bytes()).await.unwrap();
            }
            seen_auths
        });

        let keys = Keys::generate();
        // Force a JSON payload whose Base64url encoding differs from padded standard Base64.
        let pre_signed = BlossomClient::sign_list_authorization(
            &keys,
            vec!["127.0.0.1".to_string()],
            Timestamp::from_secs(2_000_000_000),
            "??>>==+/_PAD",
        )
        .await
        .unwrap();
        assert!(
            BlossomClient::reencode_auth_header_standard(&pre_signed).is_some(),
            "test fixture must exercise base64url->standard legacy fallback"
        );

        let base_url = Url::parse(&format!("http://{address}")).unwrap();
        let page = BlossomClient::new(base_url)
            .list_blobs_page(
                &keys.public_key(),
                BlossomListOptions::default(),
                Some(BlossomAuthorizationOptions {
                    pre_signed_auth: Some(pre_signed),
                    ..Default::default()
                }),
                None::<&Keys>,
                None,
            )
            .await
            .unwrap();
        assert!(page.is_empty());

        let auths = handle.await.unwrap();
        assert_eq!(auths.len(), 2);
        let first_token = auths[0]
            .split_once("Nostr ")
            .map(|(_, t)| t.trim())
            .unwrap();
        assert!(
            !first_token.contains('+') && !first_token.contains('/') && !first_token.contains('='),
            "first attempt MUST use BUD-11 URL_SAFE_NO_PAD, got {first_token}"
        );
        let second_token = auths[1]
            .split_once("Nostr ")
            .map(|(_, t)| t.trim())
            .unwrap();
        assert!(
            STANDARD.decode(second_token.as_bytes()).is_ok(),
            "legacy retry header must decode as standard Base64, got {second_token}"
        );
        assert_ne!(first_token, second_token);
    }

    #[test]
    fn payment_headers_handle_quotes_and_keep_valid_sibling_rails() {
        let mut headers = HeaderMap::new();
        headers.insert("X-Cashu", HeaderValue::from_static("not-a-valid-creq"));
        headers.insert(
            "X-Lightning",
            HeaderValue::from_static("\"lnbc100n1validinvoice\""),
        );
        headers.insert("X-Reason", HeaderValue::from_static("\"pay 10 sats\""));

        let (requests, reason) = parse_payment_request_headers(&headers);
        assert_eq!(reason.as_deref(), Some("pay 10 sats"));
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "lightning");
        assert_eq!(requests[0].request, "lnbc100n1validinvoice");

        let mut quoted_cashu = HeaderMap::new();
        quoted_cashu.insert("X-Cashu", HeaderValue::from_static("\"creqApayload\""));
        let (cashu_reqs, _) = parse_payment_request_headers(&quoted_cashu);
        assert_eq!(cashu_reqs.len(), 1);
        assert_eq!(cashu_reqs[0].request, "creqApayload");
    }

    #[tokio::test]
    async fn preflight_maps_405_and_501_to_unsupported() {
        let hash = Sha256Hash::hash(b"preflight-405-501");
        for status_line in [
            "HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            "HTTP/1.1 501 Not Implemented\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        ] {
            let (base_url, _) = mock_server(status_line).await;
            let outcome = BlossomClient::new(base_url)
                .upload_requirements(hash, 12, Some("text/plain"), None, None::<&Keys>)
                .await
                .unwrap();
            assert_eq!(outcome, BlossomPreflight::Unsupported);
        }
    }

    #[tokio::test]
    async fn list_blobs_rejects_non_http_descriptor_urls() {
        let hash = Sha256Hash::hash(b"xss-list");
        let body = format!(
            r#"[{{"url":"javascript:alert(1)","sha256":"{hash}","size":4,"type":"text/plain","uploaded":1}}]"#
        );
        let resp = Box::leak(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .into_boxed_str(),
        );
        let (base_url, _) = mock_server(resp).await;
        let keys = Keys::generate();
        let err = BlossomClient::new(base_url)
            .list_blobs_page(
                &keys.public_key(),
                BlossomListOptions::default(),
                None,
                None::<&Keys>,
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(err.kind(), ErrorKind::Invalid);
    }

    #[tokio::test]
    async fn mirror_at_hash_rejects_newline_smuggling_and_credentials() {
        let hash = Sha256Hash::hash(b"mirror-smuggle");
        let base_url = Url::parse("https://blossom.example").unwrap();
        let client = BlossomClient::new(base_url);

        for bad_source in [
            format!("https://a.example/{hash}.bin\r\nhttps://evil.example/{hash}.bin"),
            format!("https://a.example/{hash}.bin\nhttps://evil.example/{hash}.bin"),
            format!("https://user:pass@a.example/{hash}.bin"),
            format!("http://169.254.169.254/{hash}.bin"),
            format!("https://127.0.0.1/{hash}.bin"),
            format!("https://10.0.0.1/{hash}.bin"),
            format!("https://example123456.onion/{hash}.bin"),
            format!("blossom:{hash}.bin?xs=169.254.169.254"),
            format!("blossom:{hash}.bin?xs=127.0.0.1"),
            format!("blossom:{hash}.bin?xs=example123456.onion"),
        ] {
            let err = client
                .mirror_blob_at_hash_or_402(
                    hash,
                    &[bad_source.clone()],
                    None,
                    None::<&Keys>,
                    None,
                )
                .await
                .unwrap_err();
            assert_eq!(err.kind(), ErrorKind::Invalid, "must reject {bad_source}");
        }

        // BUD-04 mirror_blob_or_402 MUST also reject private/IMDS/unproxied-.onion source URLs.
        for bad_bud04 in [
            format!("http://169.254.169.254/{hash}.bin"),
            format!("https://127.0.0.1/{hash}.bin"),
            format!("https://example123456.onion/{hash}.bin"),
        ] {
            let stub = BlobDescriptor {
                url: Url::parse(&bad_bud04).unwrap(),
                sha256: hash,
                size: 4,
                mime_type: "application/octet-stream".to_string(),
                uploaded: Timestamp::from_secs(1),
                nip94: None,
                magnet: None,
                infohash: None,
                ipfs: None,
            };
            let err = client
                .mirror_blob_or_402(&stub, None, None::<&Keys>, None)
                .await
                .unwrap_err();
            assert_eq!(err.kind(), ErrorKind::Invalid, "BUD-04 must reject {bad_bud04}");
        }
    }

    #[test]
    fn cross_origin_redirect_strips_auth_and_all_x_headers_and_validates_target() {
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, HeaderValue::from_static("Nostr token"));
        headers.insert(COOKIE, HeaderValue::from_static("session=abc"));
        headers.insert("X-Cashu", HeaderValue::from_static("cashuBsecret"));
        headers.insert("X-Lightning", HeaderValue::from_static("deadbeef"));
        headers.insert("X-Custom-Token", HeaderValue::from_static("leak"));
        headers.insert(RANGE, HeaderValue::from_static("bytes=0-10"));

        strip_sensitive_headers_for_cross_origin(&mut headers);
        assert!(!headers.contains_key(AUTHORIZATION));
        assert!(!headers.contains_key(COOKIE));
        assert!(!headers.contains_key("x-cashu"));
        assert!(!headers.contains_key("x-lightning"));
        assert!(!headers.contains_key("x-custom-token"));
        assert!(headers.contains_key(RANGE));

        let hash = Sha256Hash::hash(b"cdn-redirect");
        let initial = Url::parse(&format!("https://blossom.example/{hash}.png")).unwrap();
        // Valid same-hash HTTPS CDN redirect succeeds.
        assert!(
            validate_same_hash_redirect_target(
                &initial,
                &initial,
                &format!("https://cdn.example/blobs/{hash}.png"),
                hash,
                true,
            )
            .is_ok()
        );
        // HTTPS -> HTTP downgrade rejected.
        assert!(
            validate_same_hash_redirect_target(
                &initial,
                &initial,
                &format!("http://cdn.example/{hash}.png"),
                hash,
                true,
            )
            .is_err()
        );
        // Redirect from public origin to loopback/private host rejected.
        assert!(
            validate_same_hash_redirect_target(
                &initial,
                &initial,
                &format!("https://127.0.0.1/{hash}.png"),
                hash,
                true,
            )
            .is_err()
        );
        // Redirect with mismatched hash rejected.
        let other = Sha256Hash::hash(b"other");
        assert!(
            validate_same_hash_redirect_target(
                &initial,
                &initial,
                &format!("https://cdn.example/{other}.png"),
                hash,
                true,
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn head_blob_metadata_and_resolve_uri_follow_same_hash_307_redirects() {
        let payload = b"redirected-blob-bytes";
        let hash = Sha256Hash::hash(payload);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();

        let server = tokio::spawn(async move {
            // Serve 4 requests: HEAD -> 307 -> HEAD -> 200, then GET -> 308 -> GET -> 200.
            for idx in 0..4 {
                let (mut stream, _) = timeout(Duration::from_secs(2), listener.accept())
                    .await
                    .unwrap()
                    .unwrap();
                let mut buf = [0_u8; 4096];
                let _ = timeout(Duration::from_secs(2), stream.read(&mut buf))
                    .await
                    .unwrap()
                    .unwrap();
                let resp = match idx {
                    0 => format!(
                        "HTTP/1.1 307 Temporary Redirect\r\nLocation: /cdn/{hash}.bin\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    ),
                    1 => format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n",
                        payload.len()
                    ),
                    2 => format!(
                        "HTTP/1.1 308 Permanent Redirect\r\nLocation: /cdn/{hash}.bin\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    ),
                    _ => format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n{}",
                        payload.len(),
                        std::str::from_utf8(payload).unwrap()
                    ),
                };
                stream.write_all(resp.as_bytes()).await.unwrap();
            }
        });

        let base_url = Url::parse(&format!("http://{address}")).unwrap();
        let client = BlossomClient::new(base_url.clone());

        let head = client
            .head_blob_metadata(hash, None, None::<&Keys>)
            .await
            .unwrap();
        assert!(head.exists);
        assert_eq!(head.content_length, Some(payload.len() as u64));

        let uri = BlossomUri::new(hash, "bin");
        let resolved = client.resolve_uri(&uri, [base_url], []).await.unwrap();
        assert_eq!(resolved, payload);

        server.await.unwrap();
    }
}
