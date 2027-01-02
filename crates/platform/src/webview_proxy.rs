//! Local loopback HTTP-CONNECT -> SOCKS5h proxy bridge for native WebViews.
//!
//! Both Linux WebKitGTK (`WebsiteDataManager::set_network_proxy_settings`) and
//! Android WebView (`androidx.webkit.ProxyController`) accept an HTTP proxy URI
//! (`http://127.0.0.1:<port>`), whereas Android WebView cannot speak SOCKS5
//! directly and system WebViews otherwise bypass Rust-level SOCKS5/Tor settings.
//!
//! This module spins up a lightweight loopback-only (`127.0.0.1:0`) HTTP proxy
//! listener on demand that translates both `CONNECT host:port` tunnels and
//! origin-forwarded HTTP requests into SOCKS5h (`ATYP=0x03`, remote DNS
//! resolution) connections to the user's configured proxy — eliminating clearnet
//! IP & DNS leaks for inline WebView images, video, audio, and avatars without
//! buffering large media bodies in memory (preserving HTTP Range `206` seeking).

use std::net::SocketAddr;
use std::sync::{OnceLock, RwLock};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

/// Upstream routing target used by the local WebView proxy bridge.
#[derive(Clone, PartialEq, Eq)]
enum BridgeUpstream {
    /// No proxy configured (bridge stays idle and refuses any connection — fail closed).
    Direct,
    /// Route traffic through an upstream SOCKS5h server (with remote DNS resolution).
    Socks5h {
        host: String,
        port: u16,
        username: Option<String>,
        password: Option<String>,
        onion_only: bool,
    },
    /// Route traffic through a credentialed upstream HTTP proxy via the local loopback
    /// bridge, injecting `Proxy-Authorization: Basic ...` so Android `ProxyController`
    /// and WebKitGTK never receive inline `user:pass@` URLs.
    HttpProxy {
        host: String,
        port: u16,
        username: Option<String>,
        password: Option<String>,
    },
    /// Upstream is an unauthenticated HTTP(S) proxy (`scheme://host:port`) — WebView can
    /// use it directly.
    UpstreamHttp(String),
    /// Configured proxy specification was invalid (or unsupported credentialed HTTPS proxy):
    /// fail closed!
    FailedClosed,
}

impl std::fmt::Debug for BridgeUpstream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Direct => f.write_str("Direct"),
            Self::Socks5h {
                host,
                port,
                username,
                password,
                onion_only,
            } => f
                .debug_struct("Socks5h")
                .field("host", host)
                .field("port", port)
                .field("username", &username.as_ref().map(|_| "<redacted>"))
                .field("password", &password.as_ref().map(|_| "<redacted>"))
                .field("onion_only", onion_only)
                .finish(),
            Self::HttpProxy {
                host,
                port,
                username,
                password,
            } => f
                .debug_struct("HttpProxy")
                .field("host", host)
                .field("port", port)
                .field("username", &username.as_ref().map(|_| "<redacted>"))
                .field("password", &password.as_ref().map(|_| "<redacted>"))
                .finish(),
            Self::UpstreamHttp(url) => f
                .debug_tuple("UpstreamHttp")
                .field(&crate::http::redact_proxy_url(url))
                .finish(),
            Self::FailedClosed => f.write_str("FailedClosed"),
        }
    }
}

static UPSTREAM: OnceLock<RwLock<BridgeUpstream>> = OnceLock::new();
static BRIDGE_ADDR: OnceLock<RwLock<Option<SocketAddr>>> = OnceLock::new();

fn upstream_state() -> &'static RwLock<BridgeUpstream> {
    UPSTREAM.get_or_init(|| RwLock::new(BridgeUpstream::Direct))
}

fn bridge_addr_state() -> &'static RwLock<Option<SocketAddr>> {
    BRIDGE_ADDR.get_or_init(|| RwLock::new(None))
}

/// Returns `true` if `host` refers to a loopback address that must bypass the
/// upstream proxy (local relays, local assets, `*.localhost`).
pub fn is_loopback_host(host: &str) -> bool {
    let h = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if h == "localhost" || h.ends_with(".localhost") || h == "::1" {
        return true;
    }
    if let Ok(ip) = h.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v4) => v4.is_loopback(),
            std::net::IpAddr::V6(v6) => {
                v6.is_loopback()
                    || v6
                        .to_ipv4_mapped()
                        .is_some_and(|v4| v4.is_loopback())
            }
        };
    }
    false
}

fn has_proxy_auth(username: Option<&str>, password: Option<&str>) -> bool {
    username.is_some() || password.is_some()
}

fn basic_proxy_auth_header(username: Option<&str>, password: Option<&str>) -> Option<String> {
    if !has_proxy_auth(username, password) {
        return None;
    }
    use base64::Engine as _;
    let raw = format!("{}:{}", username.unwrap_or(""), password.unwrap_or(""));
    let encoded = base64::engine::general_purpose::STANDARD.encode(raw.as_bytes());
    Some(format!("Proxy-Authorization: Basic {encoded}\r\n"))
}

/// Parse a user-configured proxy spec into a [`BridgeUpstream`].
fn parse_bridge_upstream(raw: &str) -> BridgeUpstream {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return BridgeUpstream::Direct;
    }
    let (onion_only, normalized) = if let Some(rest) = trimmed.strip_prefix("onion://") {
        (true, format!("socks5h://{rest}"))
    } else if let Some(rest) = trimmed.strip_prefix("socks5://") {
        (false, format!("socks5h://{rest}"))
    } else if trimmed.contains("://") {
        (false, trimmed.to_string())
    } else {
        (false, format!("socks5h://{trimmed}"))
    };

    let Ok(url) = reqwest::Url::parse(&normalized) else {
        return BridgeUpstream::FailedClosed;
    };
    let Some(host) = crate::http::url_connect_host(&url) else {
        return BridgeUpstream::FailedClosed;
    };
    let Some(port) = url.port_or_known_default() else {
        return BridgeUpstream::FailedClosed;
    };

    let username =
        (!url.username().is_empty()).then(|| crate::http::decode_percent_encoded(url.username()));
    let password = url.password().map(crate::http::decode_percent_encoded);
    let has_creds = has_proxy_auth(username.as_deref(), password.as_deref());

    match url.scheme() {
        "socks5h" | "socks5" => BridgeUpstream::Socks5h {
            host,
            port,
            username,
            password,
            onion_only,
        },
        "http" => {
            if has_creds {
                BridgeUpstream::HttpProxy {
                    host,
                    port,
                    username,
                    password,
                }
            } else {
                let authority_host = crate::http::format_host_for_authority(&host);
                BridgeUpstream::UpstreamHttp(format!("http://{authority_host}:{port}"))
            }
        }
        "https" => {
            if has_creds {
                // Never pass inline credentials to Android ProxyController (fails open)
                // and never send Basic auth in plaintext over TCP to an https:// proxy.
                log::warn!(
                    "Credentialed https:// WebView proxy requires TLS proxy tunneling; failing closed"
                );
                BridgeUpstream::FailedClosed
            } else {
                let authority_host = crate::http::format_host_for_authority(&host);
                BridgeUpstream::UpstreamHttp(format!("https://{authority_host}:{port}"))
            }
        }
        _ => BridgeUpstream::FailedClosed,
    }
}

/// Ensure the local loopback proxy listener is running and return its `SocketAddr`.
fn ensure_bridge_started() -> Option<SocketAddr> {
    if let Some(addr) = *bridge_addr_state().read().unwrap_or_else(|e| e.into_inner()) {
        return Some(addr);
    }

    let std_listener = match std::net::TcpListener::bind("127.0.0.1:0") {
        Ok(l) => l,
        Err(e) => {
            log::error!("Failed to bind local WebView proxy bridge: {e}");
            return None;
        }
    };
    if let Err(e) = std_listener.set_nonblocking(true) {
        log::error!("Failed to set WebView proxy bridge nonblocking: {e}");
        return None;
    }
    let local_addr = match std_listener.local_addr() {
        Ok(a) => a,
        Err(e) => {
            log::error!("Failed to query WebView proxy bridge addr: {e}");
            return None;
        }
    };

    {
        let mut guard = bridge_addr_state()
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = *guard {
            return Some(existing);
        }
        *guard = Some(local_addr);
    }

    // Spawn on an active Tokio runtime if present, otherwise on a lightweight dedicated thread.
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            run_bridge_loop(std_listener).await;
        });
    } else {
        let _ = std::thread::Builder::new()
            .name("nb-webview-proxy".to_string())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        log::error!("WebView proxy bridge runtime failed: {e}");
                        return;
                    }
                };
                rt.block_on(run_bridge_loop(std_listener));
            });
    }

    log::info!("Started local WebView HTTP-CONNECT->SOCKS5h bridge on {local_addr}");
    Some(local_addr)
}

async fn run_bridge_loop(std_listener: std::net::TcpListener) {
    let listener = match TcpListener::from_std(std_listener) {
        Ok(l) => l,
        Err(e) => {
            log::error!("WebView proxy bridge TcpListener::from_std failed: {e}");
            return;
        }
    };
    loop {
        match listener.accept().await {
            Ok((stream, _peer)) => {
                let _ = stream.set_nodelay(true);
                tokio::spawn(async move {
                    if let Err(e) = handle_client(stream).await {
                        log::trace!("WebView proxy client closed: {e}");
                    }
                });
            }
            Err(e) => {
                log::warn!("WebView proxy accept error: {e}");
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        }
    }
}

async fn handle_client(stream: TcpStream) -> Result<(), String> {
    let upstream = upstream_state()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    handle_client_with_upstream(stream, upstream).await
}

async fn handle_client_with_upstream(
    stream: TcpStream,
    upstream: BridgeUpstream,
) -> Result<(), String> {
    let mut reader = BufReader::new(stream);
    let mut request_line = String::new();
    let n = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        reader.read_line(&mut request_line),
    )
    .await
    .map_err(|_| "request line timeout".to_string())?
    .map_err(|e| format!("read request line: {e}"))?;
    if n == 0 {
        return Ok(());
    }

    let mut parts = request_line.trim_end_matches(['\r', '\n']).split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("").to_string();
    let version = parts.next().unwrap_or("HTTP/1.1").to_string();
    if method.is_empty() || target.is_empty() {
        return Err("malformed HTTP proxy request".to_string());
    }

    let mut headers = Vec::new();
    let mut header_bytes = 0usize;
    loop {
        let mut line = String::new();
        let read = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            reader.read_line(&mut line),
        )
        .await
        .map_err(|_| "header timeout".to_string())?
        .map_err(|e| format!("read header: {e}"))?;
        if read == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        header_bytes += read;
        if header_bytes > 64 * 1024 {
            return Err("proxy request headers too large".to_string());
        }
        headers.push(line);
    }

    if method.eq_ignore_ascii_case("CONNECT") {
        let (host, port) = parse_host_port(&target, 443)
            .ok_or_else(|| format!("invalid CONNECT target: {target}"))?;
        let (mut upstream_stream, upstream_leftover) =
            match connect_target_for_tunnel(&upstream, &host, port).await {
                Ok(res) => res,
                Err(e) => {
                    let mut client = reader.into_inner();
                    let _ = client
                        .write_all(
                            b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        )
                        .await;
                    return Err(e);
                }
            };
        let client_leftover = reader.buffer().to_vec();
        let mut client = reader.into_inner();
        client
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await
            .map_err(|e| format!("write 200: {e}"))?;
        if !upstream_leftover.is_empty() {
            client
                .write_all(&upstream_leftover)
                .await
                .map_err(|e| format!("write initial tunnel bytes: {e}"))?;
        }
        if !client_leftover.is_empty() {
            upstream_stream
                .write_all(&client_leftover)
                .await
                .map_err(|e| format!("write initial client bytes: {e}"))?;
        }
        let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream_stream).await;
        Ok(())
    } else {
        // Plain HTTP proxy request: `GET http://example.com/path HTTP/1.1`
        // Strictly reject plaintext `https://` or other schemes in this non-CONNECT branch,
        // handle a SINGLE origin request per socket, and force `Connection: close` in both
        // directions so a WebView's persistent proxy socket can never reuse an upstream
        // connection across origins.
        let parsed = reqwest::Url::parse(&target)
            .map_err(|e| format!("invalid proxy URL '{target}': {e}"))?;
        if parsed.scheme() != "http" {
            let mut client = reader.into_inner();
            let _ = client
                .write_all(
                    b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )
                .await;
            return Err(format!(
                "unsupported non-CONNECT proxy URL scheme '{}' (HTTPS must use CONNECT)",
                parsed.scheme()
            ));
        }
        let host = crate::http::url_connect_host(&parsed)
            .ok_or_else(|| "missing host in proxy request".to_string())?;
        let port = parsed.port_or_known_default().unwrap_or(80);
        let req_framing = parse_http_body_framing(&headers)?;

        let mut origin_path = parsed.path().to_string();
        if let Some(q) = parsed.query() {
            origin_path.push('?');
            origin_path.push_str(q);
        }

        let (mut upstream_stream, req_buf) = match &upstream {
            BridgeUpstream::HttpProxy {
                host: proxy_host,
                port: proxy_port,
                username,
                password,
            } if !is_loopback_host(&host) => {
                let s = match connect_tcp_with_timeout(proxy_host, *proxy_port).await {
                    Ok(s) => s,
                    Err(e) => {
                        let mut client = reader.into_inner();
                        let _ = client
                            .write_all(
                                b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            )
                            .await;
                        return Err(e);
                    }
                };
                let authority_host = crate::http::format_host_for_authority(&host);
                let proxy_target_uri = if let Some(explicit_port) = parsed.port() {
                    format!("http://{authority_host}:{explicit_port}{origin_path}")
                } else {
                    format!("http://{authority_host}{origin_path}")
                };
                let req_buf = build_single_shot_http_proxy_request(
                    &method,
                    &proxy_target_uri,
                    &version,
                    &host,
                    parsed.port(),
                    username.as_deref(),
                    password.as_deref(),
                    &headers,
                );
                (s, req_buf)
            }
            _ => {
                let s = match connect_target(&upstream, &host, port).await {
                    Ok(s) => s,
                    Err(e) => {
                        let mut client = reader.into_inner();
                        let _ = client
                            .write_all(
                                b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                            )
                            .await;
                        return Err(e);
                    }
                };
                let req_buf = build_single_shot_http_request(
                    &method,
                    &origin_path,
                    &version,
                    &host,
                    parsed.port(),
                    &headers,
                );
                (s, req_buf)
            }
        };
        upstream_stream
            .write_all(req_buf.as_bytes())
            .await
            .map_err(|e| format!("forward HTTP headers: {e}"))?;

        // Forward ONLY the single request's body (never subsequent pipelined/keep-alive requests).
        match req_framing {
            HttpBodyFraming::Chunked => {
                copy_chunked_body(&mut reader, &mut upstream_stream).await?;
            }
            HttpBodyFraming::ContentLength(len) if len > 0 => {
                let mut limited = (&mut reader).take(len);
                tokio::io::copy(&mut limited, &mut upstream_stream)
                    .await
                    .map_err(|e| format!("forward HTTP request body: {e}"))?;
            }
            _ => {}
        }
        upstream_stream
            .flush()
            .await
            .map_err(|e| format!("flush HTTP request: {e}"))?;

        let mut client = reader.into_inner();
        let mut upstream_reader = BufReader::new(&mut upstream_stream);

        // Read response headers (passing through any 1xx interim headers, then forcing
        // `Connection: close` on the final response so the WebView closes this socket).
        let mut interim_count = 0usize;
        let (status_code, resp_headers) = loop {
            let mut status_line = String::new();
            let sn = tokio::time::timeout(
                std::time::Duration::from_secs(30),
                upstream_reader.read_line(&mut status_line),
            )
            .await
            .map_err(|_| "upstream response status timeout".to_string())?
            .map_err(|e| format!("read upstream status line: {e}"))?;
            if sn == 0 {
                return Err("upstream closed before response".to_string());
            }

            let mut resp_headers = Vec::new();
            let mut resp_header_bytes = 0usize;
            loop {
                let mut line = String::new();
                let rn = tokio::time::timeout(
                    std::time::Duration::from_secs(30),
                    upstream_reader.read_line(&mut line),
                )
                .await
                .map_err(|_| "upstream response header timeout".to_string())?
                .map_err(|e| format!("read upstream header: {e}"))?;
                if rn == 0 || line == "\r\n" || line == "\n" {
                    break;
                }
                resp_header_bytes += rn;
                if resp_header_bytes > 64 * 1024 {
                    return Err("upstream response headers too large".to_string());
                }
                resp_headers.push(line);
            }

            let code = status_line
                .split_whitespace()
                .nth(1)
                .and_then(|s| s.parse::<u16>().ok())
                .unwrap_or(200);
            if (100..200).contains(&code) && code != 101 && interim_count < 4 {
                interim_count += 1;
                client
                    .write_all(status_line.as_bytes())
                    .await
                    .map_err(|e| format!("forward 1xx status: {e}"))?;
                for h in &resp_headers {
                    client
                        .write_all(h.as_bytes())
                        .await
                        .map_err(|e| format!("forward 1xx header: {e}"))?;
                }
                client
                    .write_all(b"\r\n")
                    .await
                    .map_err(|e| format!("forward 1xx end: {e}"))?;
                continue;
            }

            let out_headers = rewrite_response_headers_close(&status_line, &resp_headers);
            client
                .write_all(out_headers.as_bytes())
                .await
                .map_err(|e| format!("forward response headers: {e}"))?;
            break (code, resp_headers);
        };

        let has_no_body = method.eq_ignore_ascii_case("HEAD")
            || matches!(status_code, 204 | 304)
            || (100..200).contains(&status_code);
        if !has_no_body {
            match parse_http_body_framing(&resp_headers)? {
                HttpBodyFraming::Chunked => {
                    copy_chunked_body(&mut upstream_reader, &mut client).await?;
                }
                HttpBodyFraming::ContentLength(len) => {
                    let mut limited = (&mut upstream_reader).take(len);
                    let _ = tokio::io::copy(&mut limited, &mut client).await;
                }
                HttpBodyFraming::None => {
                    let _ = tokio::io::copy(&mut upstream_reader, &mut client).await;
                }
            }
        }
        let _ = client.flush().await;
        let _ = client.shutdown().await;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HttpBodyFraming {
    None,
    ContentLength(u64),
    Chunked,
}

fn parse_http_body_framing(headers: &[String]) -> Result<HttpBodyFraming, String> {
    let mut is_chunked = false;
    let mut content_length: Option<u64> = None;
    for h in headers {
        let Some((name, val)) = h.split_once(':') else {
            continue;
        };
        let name_trim = name.trim();
        let val_trim = val.trim();
        if name_trim.eq_ignore_ascii_case("transfer-encoding") {
            if val_trim.to_ascii_lowercase().contains("chunked") {
                is_chunked = true;
            }
        } else if name_trim.eq_ignore_ascii_case("content-length") {
            let parsed = val_trim
                .parse::<u64>()
                .map_err(|_| format!("invalid Content-Length '{val_trim}'"))?;
            if let Some(prev) = content_length
                && prev != parsed
            {
                return Err("conflicting Content-Length headers".to_string());
            }
            content_length = Some(parsed);
        }
    }
    if is_chunked {
        Ok(HttpBodyFraming::Chunked)
    } else if let Some(len) = content_length {
        Ok(HttpBodyFraming::ContentLength(len))
    } else {
        Ok(HttpBodyFraming::None)
    }
}

fn build_single_shot_http_request(
    method: &str,
    origin_path: &str,
    version: &str,
    host: &str,
    explicit_port: Option<u16>,
    headers: &[String],
) -> String {
    let mut req_buf = format!("{method} {origin_path} {version}\r\n");
    let host_header = crate::http::format_host_for_authority(host);
    if let Some(port) = explicit_port {
        req_buf.push_str(&format!("Host: {host_header}:{port}\r\n"));
    } else {
        req_buf.push_str(&format!("Host: {host_header}\r\n"));
    }
    for h in headers {
        let lower = h.to_ascii_lowercase();
        if lower.starts_with("proxy-connection:")
            || lower.starts_with("proxy-authorization:")
            || lower.starts_with("connection:")
            || lower.starts_with("keep-alive:")
            || lower.starts_with("host:")
        {
            continue;
        }
        req_buf.push_str(h);
    }
    req_buf.push_str("Connection: close\r\n\r\n");
    req_buf
}

#[allow(clippy::too_many_arguments)]
fn build_single_shot_http_proxy_request(
    method: &str,
    proxy_target_uri: &str,
    version: &str,
    host: &str,
    explicit_port: Option<u16>,
    username: Option<&str>,
    password: Option<&str>,
    headers: &[String],
) -> String {
    let mut req_buf = format!("{method} {proxy_target_uri} {version}\r\n");
    let host_header = crate::http::format_host_for_authority(host);
    if let Some(port) = explicit_port {
        req_buf.push_str(&format!("Host: {host_header}:{port}\r\n"));
    } else {
        req_buf.push_str(&format!("Host: {host_header}\r\n"));
    }
    if let Some(auth_hdr) = basic_proxy_auth_header(username, password) {
        req_buf.push_str(&auth_hdr);
    }
    for h in headers {
        let lower = h.to_ascii_lowercase();
        if lower.starts_with("proxy-connection:")
            || lower.starts_with("proxy-authorization:")
            || lower.starts_with("connection:")
            || lower.starts_with("keep-alive:")
            || lower.starts_with("host:")
        {
            continue;
        }
        req_buf.push_str(h);
    }
    req_buf.push_str("Proxy-Connection: close\r\nConnection: close\r\n\r\n");
    req_buf
}

fn rewrite_response_headers_close(status_line: &str, headers: &[String]) -> String {
    let mut out = String::from(status_line);
    for h in headers {
        let lower = h.to_ascii_lowercase();
        if lower.starts_with("connection:")
            || lower.starts_with("keep-alive:")
            || lower.starts_with("proxy-connection:")
        {
            continue;
        }
        out.push_str(h);
    }
    out.push_str("Connection: close\r\n\r\n");
    out
}

async fn copy_chunked_body<R, W>(reader: &mut R, writer: &mut W) -> Result<(), String>
where
    R: tokio::io::AsyncBufRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    loop {
        let mut size_line = String::new();
        let n = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            reader.read_line(&mut size_line),
        )
        .await
        .map_err(|_| "chunk size line timeout".to_string())?
        .map_err(|e| format!("read chunk size: {e}"))?;
        if n == 0 {
            return Err("unexpected EOF in chunked body".to_string());
        }
        writer
            .write_all(size_line.as_bytes())
            .await
            .map_err(|e| format!("write chunk size: {e}"))?;
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let chunk_size = u64::from_str_radix(size_hex, 16)
            .map_err(|_| format!("invalid chunk size '{size_hex}'"))?;
        if chunk_size == 0 {
            loop {
                let mut trailer = String::new();
                let tn = tokio::time::timeout(
                    std::time::Duration::from_secs(30),
                    reader.read_line(&mut trailer),
                )
                .await
                .map_err(|_| "chunk trailer timeout".to_string())?
                .map_err(|e| format!("read chunk trailer: {e}"))?;
                if tn == 0 {
                    break;
                }
                writer
                    .write_all(trailer.as_bytes())
                    .await
                    .map_err(|e| format!("write chunk trailer: {e}"))?;
                if trailer == "\r\n" || trailer == "\n" {
                    break;
                }
            }
            return Ok(());
        }
        let mut limited = (&mut *reader).take(chunk_size);
        let copied = tokio::io::copy(&mut limited, writer)
            .await
            .map_err(|e| format!("copy chunk payload: {e}"))?;
        if copied < chunk_size {
            return Err("truncated chunk payload".to_string());
        }
        let mut crlf = String::new();
        let cn = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            reader.read_line(&mut crlf),
        )
        .await
        .map_err(|_| "chunk CRLF timeout".to_string())?
        .map_err(|e| format!("read chunk CRLF: {e}"))?;
        if cn == 0 {
            return Err("missing chunk CRLF".to_string());
        }
        writer
            .write_all(crlf.as_bytes())
            .await
            .map_err(|e| format!("write chunk CRLF: {e}"))?;
    }
}

fn parse_host_port(target: &str, default_port: u16) -> Option<(String, u16)> {
    let trimmed = target.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        let end = rest.find(']')?;
        let host = &rest[..end];
        if host.is_empty() {
            return None;
        }
        let after = &rest[end + 1..];
        let port = if let Some(p) = after.strip_prefix(':') {
            p.parse::<u16>().ok()?
        } else if after.is_empty() {
            default_port
        } else {
            return None;
        };
        return Some((host.to_string(), port));
    }
    if let Some((h, p)) = trimmed.rsplit_once(':')
        && !h.contains(':')
        && !h.is_empty()
        && let Ok(port) = p.parse::<u16>()
    {
        return Some((h.to_string(), port));
    }
    if !trimmed.is_empty() && !trimmed.contains(':') {
        Some((trimmed.to_string(), default_port))
    } else {
        None
    }
}

async fn connect_tcp_with_timeout(host: &str, port: u16) -> Result<TcpStream, String> {
    let dial_host = host
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host.trim());
    let stream = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        TcpStream::connect((dial_host, port)),
    )
    .await
    .map_err(|_| "upstream proxy TCP connect timeout".to_string())?
    .map_err(|e| format!("upstream proxy TCP connect error: {e}"))?;
    let _ = stream.set_nodelay(true);
    Ok(stream)
}

async fn connect_via_http_proxy_connect(
    proxy_host: &str,
    proxy_port: u16,
    username: Option<&str>,
    password: Option<&str>,
    target_host: &str,
    target_port: u16,
) -> Result<(TcpStream, Vec<u8>), String> {
    let mut stream = connect_tcp_with_timeout(proxy_host, proxy_port).await?;
    let target_authority = format!(
        "{}:{target_port}",
        crate::http::format_host_for_authority(target_host)
    );
    let mut req = format!(
        "CONNECT {target_authority} HTTP/1.1\r\nHost: {target_authority}\r\nProxy-Connection: keep-alive\r\n"
    );
    if let Some(auth_hdr) = basic_proxy_auth_header(username, password) {
        req.push_str(&auth_hdr);
    }
    req.push_str("\r\n");

    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| format!("upstream HTTP proxy CONNECT write: {e}"))?;
    stream
        .flush()
        .await
        .map_err(|e| format!("upstream HTTP proxy CONNECT flush: {e}"))?;

    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    let sn = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        reader.read_line(&mut status_line),
    )
    .await
    .map_err(|_| "upstream HTTP proxy CONNECT response timeout".to_string())?
    .map_err(|e| format!("upstream HTTP proxy CONNECT status read: {e}"))?;
    if sn == 0 {
        return Err("upstream HTTP proxy closed before CONNECT response".to_string());
    }
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);

    let mut header_bytes = 0usize;
    loop {
        let mut line = String::new();
        let rn = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            reader.read_line(&mut line),
        )
        .await
        .map_err(|_| "upstream HTTP proxy CONNECT header timeout".to_string())?
        .map_err(|e| format!("upstream HTTP proxy CONNECT header read: {e}"))?;
        if rn == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        header_bytes += rn;
        if header_bytes > 64 * 1024 {
            return Err("upstream HTTP proxy CONNECT headers too large".to_string());
        }
    }

    if !(200..300).contains(&status_code) {
        return Err(format!(
            "upstream HTTP proxy CONNECT rejected with status {status_code}"
        ));
    }

    let leftover = reader.buffer().to_vec();
    Ok((reader.into_inner(), leftover))
}

async fn connect_target_for_tunnel(
    upstream: &BridgeUpstream,
    target_host: &str,
    target_port: u16,
) -> Result<(TcpStream, Vec<u8>), String> {
    let dial_target = target_host
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(target_host.trim());

    match upstream {
        BridgeUpstream::FailedClosed => {
            return Err("proxy misconfigured; failing closed".to_string());
        }
        BridgeUpstream::Direct => {
            return Err(
                "WebView proxy bridge inactive (direct mode); refusing connection".to_string(),
            );
        }
        BridgeUpstream::UpstreamHttp(_) => {
            return Err("unexpected bridge traffic for direct HTTP upstream".to_string());
        }
        BridgeUpstream::Socks5h { .. } | BridgeUpstream::HttpProxy { .. } => {}
    }

    if is_loopback_host(dial_target) {
        let stream = connect_tcp_with_timeout(dial_target, target_port)
            .await
            .map_err(|e| format!("direct loopback connect failed: {e}"))?;
        return Ok((stream, Vec::new()));
    }

    match upstream {
        BridgeUpstream::Socks5h {
            host,
            port,
            username,
            password,
            onion_only,
        } => {
            if *onion_only && !crate::http::is_onion_host(dial_target) {
                let stream = connect_tcp_with_timeout(dial_target, target_port)
                    .await
                    .map_err(|e| format!("direct clearnet connect failed: {e}"))?;
                return Ok((stream, Vec::new()));
            }
            let stream = connect_via_socks5h(
                host,
                *port,
                username.as_deref(),
                password.as_deref(),
                dial_target,
                target_port,
            )
            .await?;
            Ok((stream, Vec::new()))
        }
        BridgeUpstream::HttpProxy {
            host,
            port,
            username,
            password,
        } => {
            connect_via_http_proxy_connect(
                host,
                *port,
                username.as_deref(),
                password.as_deref(),
                dial_target,
                target_port,
            )
            .await
        }
        BridgeUpstream::FailedClosed | BridgeUpstream::Direct | BridgeUpstream::UpstreamHttp(_) => {
            unreachable!("handled above")
        }
    }
}

async fn connect_target(
    upstream: &BridgeUpstream,
    target_host: &str,
    target_port: u16,
) -> Result<TcpStream, String> {
    connect_target_for_tunnel(upstream, target_host, target_port)
        .await
        .map(|(stream, _)| stream)
}

/// Minimal RFC 1928 + RFC 1929 SOCKS5h client (`ATYP=0x03` remote domain resolution,
/// `ATYP=0x01`/`0x04` for IPv4/IPv6 literals, supporting single-sided or dual RFC 1929
/// credentials including empty username/password for Tor stream isolation).
pub async fn connect_via_socks5h(
    proxy_host: &str,
    proxy_port: u16,
    username: Option<&str>,
    password: Option<&str>,
    target_host: &str,
    target_port: u16,
) -> Result<TcpStream, String> {
    let dial_proxy = proxy_host
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(proxy_host.trim());
    let mut stream = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        TcpStream::connect((dial_proxy, proxy_port)),
    )
    .await
    .map_err(|_| "SOCKS5 connect timeout".to_string())?
    .map_err(|e| format!("SOCKS5 connect error: {e}"))?;
    let _ = stream.set_nodelay(true);

    const SOCKS5_IO_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

    let has_auth = has_proxy_auth(username, password);
    if has_auth {
        tokio::time::timeout(
            SOCKS5_IO_TIMEOUT,
            stream.write_all(&[0x05, 0x02, 0x00, 0x02]),
        )
        .await
        .map_err(|_| "SOCKS5 greeting write timeout".to_string())?
        .map_err(|e| format!("SOCKS5 greeting write: {e}"))?;
    } else {
        tokio::time::timeout(SOCKS5_IO_TIMEOUT, stream.write_all(&[0x05, 0x01, 0x00]))
            .await
            .map_err(|_| "SOCKS5 greeting write timeout".to_string())?
            .map_err(|e| format!("SOCKS5 greeting write: {e}"))?;
    }

    let mut resp = [0u8; 2];
    tokio::time::timeout(SOCKS5_IO_TIMEOUT, stream.read_exact(&mut resp))
        .await
        .map_err(|_| "SOCKS5 greeting read timeout".to_string())?
        .map_err(|e| format!("SOCKS5 greeting read: {e}"))?;
    if resp[0] != 0x05 {
        return Err(format!("invalid SOCKS5 version {}", resp[0]));
    }
    match resp[1] {
        0x00 => {}
        0x02 => {
            let user = username.unwrap_or("").as_bytes();
            let pass = password.unwrap_or("").as_bytes();
            if user.len() > 255 || pass.len() > 255 {
                return Err("SOCKS5 credentials exceed 255 bytes".to_string());
            }
            let mut auth = Vec::with_capacity(3 + user.len() + pass.len());
            auth.push(0x01);
            auth.push(user.len() as u8);
            auth.extend_from_slice(user);
            auth.push(pass.len() as u8);
            auth.extend_from_slice(pass);
            tokio::time::timeout(SOCKS5_IO_TIMEOUT, stream.write_all(&auth))
                .await
                .map_err(|_| "SOCKS5 auth write timeout".to_string())?
                .map_err(|e| format!("SOCKS5 auth write: {e}"))?;
            let mut auth_resp = [0u8; 2];
            tokio::time::timeout(SOCKS5_IO_TIMEOUT, stream.read_exact(&mut auth_resp))
                .await
                .map_err(|_| "SOCKS5 auth read timeout".to_string())?
                .map_err(|e| format!("SOCKS5 auth read: {e}"))?;
            if auth_resp[0] != 0x01 || auth_resp[1] != 0x00 {
                return Err("SOCKS5 authentication failed".to_string());
            }
        }
        other => return Err(format!("SOCKS5 unsupported auth method 0x{other:02x}")),
    }

    let clean_target = target_host
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(target_host.trim());
    let dial_target = if crate::http::is_onion_host(clean_target) {
        clean_target.trim_end_matches('.')
    } else {
        clean_target
    };
    let mut req = Vec::with_capacity(7 + dial_target.len());
    req.extend_from_slice(&[0x05, 0x01, 0x00]);
    match dial_target.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(v4)) => {
            req.push(0x01);
            req.extend_from_slice(&v4.octets());
        }
        Ok(std::net::IpAddr::V6(v6)) => {
            req.push(0x04);
            req.extend_from_slice(&v6.octets());
        }
        Err(_) => {
            let host_bytes = dial_target.as_bytes();
            if host_bytes.is_empty() || host_bytes.len() > 255 {
                return Err("target hostname length out of range (1..=255)".to_string());
            }
            req.push(0x03);
            req.push(host_bytes.len() as u8);
            req.extend_from_slice(host_bytes);
        }
    }
    req.extend_from_slice(&target_port.to_be_bytes());
    tokio::time::timeout(SOCKS5_IO_TIMEOUT, stream.write_all(&req))
        .await
        .map_err(|_| "SOCKS5 CONNECT write timeout".to_string())?
        .map_err(|e| format!("SOCKS5 CONNECT write: {e}"))?;

    let mut hdr = [0u8; 4];
    tokio::time::timeout(std::time::Duration::from_secs(30), stream.read_exact(&mut hdr))
        .await
        .map_err(|_| "SOCKS5 CONNECT response timeout".to_string())?
        .map_err(|e| format!("SOCKS5 CONNECT read: {e}"))?;
    if hdr[0] != 0x05 || hdr[1] != 0x00 {
        return Err(format!("SOCKS5 CONNECT failed with code 0x{:02x}", hdr[1]));
    }
    match hdr[3] {
        0x01 => {
            let mut skip = [0u8; 6];
            tokio::time::timeout(SOCKS5_IO_TIMEOUT, stream.read_exact(&mut skip))
                .await
                .map_err(|_| "SOCKS5 IPv4 reply read timeout".to_string())?
                .map_err(|e| format!("SOCKS5 IPv4 reply read: {e}"))?;
        }
        0x03 => {
            let mut len = [0u8; 1];
            tokio::time::timeout(SOCKS5_IO_TIMEOUT, stream.read_exact(&mut len))
                .await
                .map_err(|_| "SOCKS5 domain len read timeout".to_string())?
                .map_err(|e| format!("SOCKS5 domain len read: {e}"))?;
            let mut skip = vec![0u8; len[0] as usize + 2];
            tokio::time::timeout(SOCKS5_IO_TIMEOUT, stream.read_exact(&mut skip))
                .await
                .map_err(|_| "SOCKS5 domain reply read timeout".to_string())?
                .map_err(|e| format!("SOCKS5 domain reply read: {e}"))?;
        }
        0x04 => {
            let mut skip = [0u8; 18];
            tokio::time::timeout(SOCKS5_IO_TIMEOUT, stream.read_exact(&mut skip))
                .await
                .map_err(|_| "SOCKS5 IPv6 reply read timeout".to_string())?
                .map_err(|e| format!("SOCKS5 IPv6 reply read: {e}"))?;
        }
        atyp => return Err(format!("SOCKS5 unexpected ATYP 0x{atyp:02x}")),
    }

    Ok(stream)
}

/// Update the active WebView proxy bridge from the user's configured proxy URL.
///
/// Returns the HTTP proxy URL the native WebView should apply (`Some("http://127.0.0.1:<port>")`,
/// `Some("http://127.0.0.1:1")` when failing closed, or `None` to restore direct mode).
/// On Desktop Linux, also enqueues [`crate::desktop_commands::DesktopCommand::ApplyWebViewProxy`].
pub fn sync_webview_proxy(proxy_url: Option<&str>) -> Option<String> {
    let upstream = proxy_url
        .map(parse_bridge_upstream)
        .unwrap_or(BridgeUpstream::Direct);
    *upstream_state().write().unwrap_or_else(|e| e.into_inner()) = upstream.clone();

    let webview_proxy_url = match upstream {
        BridgeUpstream::Direct => None,
        BridgeUpstream::UpstreamHttp(url) => Some(url),
        BridgeUpstream::Socks5h { .. } | BridgeUpstream::HttpProxy { .. } => {
            match ensure_bridge_started() {
                Some(addr) => Some(format!("http://{addr}")),
                // Fail closed if the local bridge cannot bind.
                None => Some("http://127.0.0.1:1".to_string()),
            }
        }
        BridgeUpstream::FailedClosed => Some("http://127.0.0.1:1".to_string()),
    };

    #[cfg(feature = "desktop")]
    crate::desktop_commands::send_desktop_command(
        crate::desktop_commands::DesktopCommand::ApplyWebViewProxy(webview_proxy_url.clone()),
    );

    webview_proxy_url
}

/// Return the currently active WebView proxy URL (if any), for initial boot application.
pub fn current_webview_proxy_url() -> Option<String> {
    let upstream = upstream_state()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    match upstream {
        BridgeUpstream::Direct => None,
        BridgeUpstream::UpstreamHttp(url) => Some(url),
        BridgeUpstream::Socks5h { .. } | BridgeUpstream::HttpProxy { .. } => bridge_addr_state()
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .map(|addr| format!("http://{addr}"))
            .or_else(|| Some("http://127.0.0.1:1".to_string())),
        BridgeUpstream::FailedClosed => Some("http://127.0.0.1:1".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_host_detector_handles_ipv4_ipv6_mapped_and_localhost_subdomains() {
        assert!(is_loopback_host("localhost"));
        assert!(is_loopback_host("LOCALHOST"));
        assert!(is_loopback_host("dioxus.localhost"));
        assert!(is_loopback_host("nsite.localhost"));
        assert!(is_loopback_host("127.0.0.1"));
        assert!(is_loopback_host("127.0.0.42"));
        assert!(is_loopback_host("::1"));
        assert!(is_loopback_host("[::1]"));
        assert!(is_loopback_host("::ffff:127.0.0.1"));
        assert!(is_loopback_host("[::ffff:127.0.0.1]"));
        assert!(!is_loopback_host("relay.damus.io"));
        assert!(!is_loopback_host("example.onion"));
        assert!(!is_loopback_host("192.168.1.1"));
    }

    #[test]
    fn parse_bridge_upstream_upgrades_socks5_and_fails_closed_on_invalid() {
        assert_eq!(parse_bridge_upstream(""), BridgeUpstream::Direct);
        assert_eq!(
            parse_bridge_upstream("127.0.0.1:9050"),
            BridgeUpstream::Socks5h {
                host: "127.0.0.1".to_string(),
                port: 9050,
                username: None,
                password: None,
                onion_only: false,
            }
        );
        assert_eq!(
            parse_bridge_upstream("onion://127.0.0.1:9050"),
            BridgeUpstream::Socks5h {
                host: "127.0.0.1".to_string(),
                port: 9050,
                username: None,
                password: None,
                onion_only: true,
            }
        );
        assert_eq!(
            parse_bridge_upstream("socks5://user:pass@127.0.0.1:9150"),
            BridgeUpstream::Socks5h {
                host: "127.0.0.1".to_string(),
                port: 9150,
                username: Some("user".to_string()),
                password: Some("pass".to_string()),
                onion_only: false,
            }
        );
        assert_eq!(parse_bridge_upstream("not-a-valid-proxy"), BridgeUpstream::FailedClosed);
    }

    #[test]
    fn parse_bridge_upstream_decodes_percent_encoded_and_password_only_socks5_credentials() {
        assert_eq!(
            parse_bridge_upstream("socks5://alice%40example.com:p%3Ass%25w0rd%201@127.0.0.1:9150"),
            BridgeUpstream::Socks5h {
                host: "127.0.0.1".to_string(),
                port: 9150,
                username: Some("alice@example.com".to_string()),
                password: Some("p:ss%w0rd 1".to_string()),
                onion_only: false,
            }
        );

        let pass_only = parse_bridge_upstream("socks5h://:secret%3Apass@127.0.0.1:9050");
        assert_eq!(
            pass_only,
            BridgeUpstream::Socks5h {
                host: "127.0.0.1".to_string(),
                port: 9050,
                username: None,
                password: Some("secret:pass".to_string()),
                onion_only: false,
            }
        );
        assert!(has_proxy_auth(None, Some("secret:pass")));
        assert!(has_proxy_auth(Some("user"), None));
        assert!(!has_proxy_auth(None, None));
    }

    #[test]
    fn parse_bridge_upstream_handles_ipv6_default_ports_and_http_proxy_bridging() {
        // IPv6 proxy host must be stored unbracketed for dialing.
        assert_eq!(
            parse_bridge_upstream("socks5h://user:p%2B1+2@[::1]:9050"),
            BridgeUpstream::Socks5h {
                host: "::1".to_string(),
                port: 9050,
                username: Some("user".to_string()),
                password: Some("p+1+2".to_string()),
                onion_only: false,
            }
        );

        // Default HTTP/HTTPS ports via `port_or_known_default()` + path/trailing-slash stripping.
        assert_eq!(
            parse_bridge_upstream("http://proxy.example"),
            BridgeUpstream::UpstreamHttp("http://proxy.example:80".to_string())
        );
        assert_eq!(
            parse_bridge_upstream("https://proxy.example"),
            BridgeUpstream::UpstreamHttp("https://proxy.example:443".to_string())
        );
        assert_eq!(
            parse_bridge_upstream("http://proxy.example:80/some/path?q=1"),
            BridgeUpstream::UpstreamHttp("http://proxy.example:80".to_string())
        );
        assert_eq!(
            parse_bridge_upstream("https://[::1]:443/"),
            BridgeUpstream::UpstreamHttp("https://[::1]:443".to_string())
        );

        // Credentialed HTTP proxy routes through the local loopback bridge (never UpstreamHttp).
        assert_eq!(
            parse_bridge_upstream("http://alice:p%3Ass+1@proxy.example:8080/path"),
            BridgeUpstream::HttpProxy {
                host: "proxy.example".to_string(),
                port: 8080,
                username: Some("alice".to_string()),
                password: Some("p:ss+1".to_string()),
            }
        );
        assert_eq!(
            parse_bridge_upstream("http://alice:secret@[::1]:8080/"),
            BridgeUpstream::HttpProxy {
                host: "::1".to_string(),
                port: 8080,
                username: Some("alice".to_string()),
                password: Some("secret".to_string()),
            }
        );

        // Credentialed HTTPS proxy must fail closed rather than exposing inline user:pass@
        // to Android ProxyController or sending credentials in plaintext over TCP.
        assert_eq!(
            parse_bridge_upstream("https://alice:secret@proxy.example:8443"),
            BridgeUpstream::FailedClosed
        );
    }

    #[test]
    fn single_shot_http_rewrites_force_connection_close_and_canonical_host() {
        let headers = vec![
            "Host: spoofed.example\r\n".to_string(),
            "Connection: keep-alive\r\n".to_string(),
            "Proxy-Connection: keep-alive\r\n".to_string(),
            "Proxy-Authorization: Basic secret\r\n".to_string(),
            "Keep-Alive: timeout=60\r\n".to_string(),
            "Accept: image/png\r\n".to_string(),
        ];
        let req = build_single_shot_http_request(
            "GET",
            "/pic.png?v=1",
            "HTTP/1.1",
            "cdn.example.com",
            None,
            &headers,
        );
        assert!(req.contains("Host: cdn.example.com\r\n"));
        assert!(!req.contains("spoofed.example"));
        assert!(!req.to_ascii_lowercase().contains("keep-alive"));
        assert!(!req.to_ascii_lowercase().contains("proxy-authorization"));
        assert!(req.ends_with("Connection: close\r\n\r\n"));

        // IPv6 literals must retain `[...]` brackets in the HTTP Host header.
        let ipv6_req = build_single_shot_http_request(
            "GET",
            "/status",
            "HTTP/1.1",
            "::1",
            Some(8080),
            &headers,
        );
        assert!(
            ipv6_req.contains("Host: [::1]:8080\r\n"),
            "expected bracketed IPv6 Host header, got: {ipv6_req}"
        );

        let resp_headers = vec![
            "Content-Length: 42\r\n".to_string(),
            "Connection: keep-alive\r\n".to_string(),
            "Keep-Alive: timeout=5\r\n".to_string(),
        ];
        let resp = rewrite_response_headers_close("HTTP/1.1 200 OK\r\n", &resp_headers);
        assert!(resp.contains("Content-Length: 42\r\n"));
        assert!(!resp.to_ascii_lowercase().contains("keep-alive"));
        assert!(resp.ends_with("Connection: close\r\n\r\n"));
    }

    #[tokio::test]
    async fn direct_upstream_refuses_connections_fail_closed() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let err = connect_target(&BridgeUpstream::Direct, "127.0.0.1", addr.port())
            .await
            .unwrap_err();
        assert!(
            err.contains("refusing connection"),
            "expected fail-closed refusal in Direct mode, got: {err}"
        );
    }

    #[tokio::test]
    async fn non_connect_plaintext_https_request_is_rejected_with_400() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let _ = handle_client_with_upstream(
                sock,
                BridgeUpstream::Socks5h {
                    host: "127.0.0.1".to_string(),
                    port: 1,
                    username: None,
                    password: None,
                    onion_only: false,
                },
            )
            .await;
        });

        let mut client = TcpStream::connect(addr).await.unwrap();
        client
            .write_all(b"GET https://example.com/secret HTTP/1.1\r\nHost: example.com\r\n\r\n")
            .await
            .unwrap();
        let mut buf = Vec::new();
        client.read_to_end(&mut buf).await.unwrap();
        let resp = String::from_utf8_lossy(&buf);
        assert!(
            resp.starts_with("HTTP/1.1 400 Bad Request"),
            "expected 400 rejection for non-CONNECT https://, got: {resp}"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn http_proxy_bridge_injects_proxy_authorization_on_connect_and_plain_http() {
        use base64::Engine as _;
        let expected_auth = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(b"alice:p:ss+1")
        );

        // 1. Mock upstream HTTP proxy for CONNECT tunnel.
        let upstream_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream_listener.local_addr().unwrap();
        let expected_auth_connect = expected_auth.clone();
        let mock_upstream_connect = tokio::spawn(async move {
            let (sock, _) = upstream_listener.accept().await.unwrap();
            let mut reader = BufReader::new(sock);
            let mut req_line = String::new();
            reader.read_line(&mut req_line).await.unwrap();
            assert_eq!(req_line, "CONNECT example.com:443 HTTP/1.1\r\n");
            let mut saw_auth = false;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                if line
                    .trim_end_matches(['\r', '\n'])
                    .eq_ignore_ascii_case(&format!("Proxy-Authorization: {expected_auth_connect}"))
                {
                    saw_auth = true;
                }
            }
            assert!(saw_auth, "upstream proxy did not receive Proxy-Authorization");
            let mut sock = reader.into_inner();
            sock.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\nHELLO")
                .await
                .unwrap();
            let mut echo = [0u8; 4];
            sock.read_exact(&mut echo).await.unwrap();
            assert_eq!(&echo, b"PING");
            sock.write_all(b"PONG").await.unwrap();
        });

        let bridge_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bridge_addr = bridge_listener.local_addr().unwrap();
        let upstream_cfg = BridgeUpstream::HttpProxy {
            host: "127.0.0.1".to_string(),
            port: upstream_addr.port(),
            username: Some("alice".to_string()),
            password: Some("p:ss+1".to_string()),
        };
        let bridge_task = tokio::spawn(async move {
            let (sock, _) = bridge_listener.accept().await.unwrap();
            handle_client_with_upstream(sock, upstream_cfg)
                .await
                .unwrap();
        });

        let mut client = TcpStream::connect(bridge_addr).await.unwrap();
        client
            .write_all(b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n")
            .await
            .unwrap();
        let mut client_reader = BufReader::new(client);
        let mut status = String::new();
        client_reader.read_line(&mut status).await.unwrap();
        assert!(status.starts_with("HTTP/1.1 200"));
        let mut blank = String::new();
        client_reader.read_line(&mut blank).await.unwrap();
        assert_eq!(blank, "\r\n");
        let mut greeting = [0u8; 5];
        client_reader.read_exact(&mut greeting).await.unwrap();
        assert_eq!(&greeting, b"HELLO");
        let mut client = client_reader.into_inner();
        client.write_all(b"PING").await.unwrap();
        let mut pong = [0u8; 4];
        client.read_exact(&mut pong).await.unwrap();
        assert_eq!(&pong, b"PONG");
        drop(client);
        mock_upstream_connect.await.unwrap();
        bridge_task.await.unwrap();

        // 2. Mock upstream HTTP proxy for plain HTTP GET forwarding.
        let upstream_http = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_http_addr = upstream_http.local_addr().unwrap();
        let expected_auth_http = expected_auth;
        let mock_upstream_http = tokio::spawn(async move {
            let (sock, _) = upstream_http.accept().await.unwrap();
            let mut reader = BufReader::new(sock);
            let mut req_line = String::new();
            reader.read_line(&mut req_line).await.unwrap();
            assert_eq!(req_line, "GET http://example.com/ok HTTP/1.1\r\n");
            let mut saw_auth = false;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                if line
                    .trim_end_matches(['\r', '\n'])
                    .eq_ignore_ascii_case(&format!("Proxy-Authorization: {expected_auth_http}"))
                {
                    saw_auth = true;
                }
            }
            assert!(saw_auth, "plain HTTP proxy did not receive Proxy-Authorization");
            let mut sock = reader.into_inner();
            sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK")
                .await
                .unwrap();
        });

        let bridge_http = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bridge_http_addr = bridge_http.local_addr().unwrap();
        let upstream_http_cfg = BridgeUpstream::HttpProxy {
            host: "127.0.0.1".to_string(),
            port: upstream_http_addr.port(),
            username: Some("alice".to_string()),
            password: Some("p:ss+1".to_string()),
        };
        let bridge_http_task = tokio::spawn(async move {
            let (sock, _) = bridge_http.accept().await.unwrap();
            handle_client_with_upstream(sock, upstream_http_cfg)
                .await
                .unwrap();
        });

        let mut http_client = TcpStream::connect(bridge_http_addr).await.unwrap();
        http_client
            .write_all(b"GET http://example.com/ok HTTP/1.1\r\nHost: example.com\r\n\r\n")
            .await
            .unwrap();
        let mut resp_bytes = Vec::new();
        http_client.read_to_end(&mut resp_bytes).await.unwrap();
        let resp_str = String::from_utf8_lossy(&resp_bytes);
        assert!(resp_str.starts_with("HTTP/1.1 200 OK"));
        assert!(resp_str.ends_with("OK"));
        mock_upstream_http.await.unwrap();
        bridge_http_task.await.unwrap();
    }

    #[tokio::test]
    async fn socks5h_dialer_authenticates_rfc1929_and_strips_onion_trailing_dot() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut greeting = [0u8; 4];
            sock.read_exact(&mut greeting).await.unwrap();
            assert_eq!(greeting, [0x05, 0x02, 0x00, 0x02]);
            // Select RFC 1929 username/password auth (0x02).
            sock.write_all(&[0x05, 0x02]).await.unwrap();
            let mut ver_ulen = [0u8; 2];
            sock.read_exact(&mut ver_ulen).await.unwrap();
            assert_eq!(ver_ulen[0], 0x01);
            let mut user = vec![0u8; ver_ulen[1] as usize];
            sock.read_exact(&mut user).await.unwrap();
            let mut plen = [0u8; 1];
            sock.read_exact(&mut plen).await.unwrap();
            let mut pass = vec![0u8; plen[0] as usize];
            sock.read_exact(&mut pass).await.unwrap();
            assert_eq!(user, b"alice");
            assert_eq!(pass, b"p@ss+word");
            sock.write_all(&[0x01, 0x00]).await.unwrap();

            // Read CONNECT request: expect ATYP=0x03 with trailing dot stripped on `.onion.`.
            let mut hdr = [0u8; 5];
            sock.read_exact(&mut hdr).await.unwrap();
            assert_eq!(&hdr[..4], &[0x05, 0x01, 0x00, 0x03]);
            let mut domain = vec![0u8; hdr[4] as usize];
            sock.read_exact(&mut domain).await.unwrap();
            assert_eq!(domain, b"example.onion");
            let mut port = [0u8; 2];
            sock.read_exact(&mut port).await.unwrap();
            assert_eq!(u16::from_be_bytes(port), 50004);
            // Send success reply with IPv4 0.0.0.0:0.
            sock.write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .await
                .unwrap();
        });

        let stream = connect_via_socks5h(
            "127.0.0.1",
            addr.port(),
            Some("alice"),
            Some("p@ss+word"),
            "example.onion.",
            50004,
        )
        .await
        .expect("RFC 1929 SOCKS5h connect should succeed");
        drop(stream);
        server.await.unwrap();
    }

    #[test]
    fn sync_webview_proxy_never_exposes_credentials_for_authenticated_http_proxies() {
        let bridged = sync_webview_proxy(Some("http://user:s3cr3t@proxy.example:8080/"))
            .expect("authenticated http proxy should bridge over loopback");
        assert!(
            bridged.starts_with("http://127.0.0.1:"),
            "expected loopback bridge URL, got: {bridged}"
        );
        assert!(!bridged.contains("user"));
        assert!(!bridged.contains("s3cr3t"));

        let https_cred = sync_webview_proxy(Some("https://user:s3cr3t@proxy.example:8443/"));
        assert_eq!(https_cred.as_deref(), Some("http://127.0.0.1:1"));

        let unauth = sync_webview_proxy(Some("http://proxy.example:8080/path"));
        assert_eq!(unauth.as_deref(), Some("http://proxy.example:8080"));

        // Restore Direct state so we leave process-global state clean.
        assert_eq!(sync_webview_proxy(None), None);
    }
}
