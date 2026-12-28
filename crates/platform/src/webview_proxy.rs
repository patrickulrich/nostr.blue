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
#[derive(Clone, Debug, PartialEq, Eq)]
enum BridgeUpstream {
    /// No proxy configured (bridge stays idle and WebView uses default direct mode).
    Direct,
    /// Route traffic through an upstream SOCKS5h server (with remote DNS resolution).
    Socks5h {
        host: String,
        port: u16,
        username: Option<String>,
        password: Option<String>,
        onion_only: bool,
    },
    /// Upstream is already an HTTP(S) proxy (`http://host:port`) — WebView can use it directly.
    UpstreamHttp(String),
    /// Configured proxy specification was invalid: fail closed!
    FailedClosed,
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
    let Some(host) = url.host_str().map(str::to_string) else {
        return BridgeUpstream::FailedClosed;
    };
    let Some(port) = url.port() else {
        return BridgeUpstream::FailedClosed;
    };

    match url.scheme() {
        "socks5h" | "socks5" => {
            let username = (!url.username().is_empty()).then(|| url.username().to_string());
            let password = url.password().map(str::to_string);
            BridgeUpstream::Socks5h {
                host,
                port,
                username,
                password,
                onion_only,
            }
        }
        "http" | "https" => BridgeUpstream::UpstreamHttp(normalized),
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

    let upstream = upstream_state()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();

    if method.eq_ignore_ascii_case("CONNECT") {
        let (host, port) = parse_host_port(&target, 443)
            .ok_or_else(|| format!("invalid CONNECT target: {target}"))?;
        let mut upstream_stream = match connect_target(&upstream, &host, port).await {
            Ok(s) => s,
            Err(e) => {
                let mut client = reader.into_inner();
                let _ = client
                    .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
                return Err(e);
            }
        };
        let mut client = reader.into_inner();
        client
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await
            .map_err(|e| format!("write 200: {e}"))?;
        let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream_stream).await;
        Ok(())
    } else {
        // Plain HTTP proxy request: `GET http://example.com/path HTTP/1.1`
        let parsed = reqwest::Url::parse(&target)
            .map_err(|e| format!("invalid proxy URL '{target}': {e}"))?;
        let host = parsed
            .host_str()
            .ok_or_else(|| "missing host in proxy request".to_string())?
            .to_string();
        let port = parsed.port_or_known_default().unwrap_or(80);
        let mut upstream_stream = match connect_target(&upstream, &host, port).await {
            Ok(s) => s,
            Err(e) => {
                let mut client = reader.into_inner();
                let _ = client
                    .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
                return Err(e);
            }
        };

        let mut origin_path = parsed.path().to_string();
        if let Some(q) = parsed.query() {
            origin_path.push('?');
            origin_path.push_str(q);
        }
        let mut req_buf = format!("{method} {origin_path} {version}\r\n");
        let mut has_host = false;
        for h in &headers {
            let lower = h.to_ascii_lowercase();
            if lower.starts_with("proxy-connection:") || lower.starts_with("proxy-authorization:") {
                continue;
            }
            if lower.starts_with("host:") {
                has_host = true;
            }
            req_buf.push_str(h);
        }
        if !has_host {
            if parsed.port().is_some() {
                req_buf.push_str(&format!("Host: {host}:{port}\r\n"));
            } else {
                req_buf.push_str(&format!("Host: {host}\r\n"));
            }
        }
        req_buf.push_str("\r\n");
        upstream_stream
            .write_all(req_buf.as_bytes())
            .await
            .map_err(|e| format!("forward HTTP headers: {e}"))?;

        // Flush any body bytes already buffered inside BufReader before bidirectional copy.
        let buffered = reader.buffer().to_vec();
        let mut client = reader.into_inner();
        if !buffered.is_empty() {
            upstream_stream
                .write_all(&buffered)
                .await
                .map_err(|e| format!("forward buffered body: {e}"))?;
        }
        let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream_stream).await;
        Ok(())
    }
}

fn parse_host_port(target: &str, default_port: u16) -> Option<(String, u16)> {
    let trimmed = target.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        let end = rest.find(']')?;
        let host = &rest[..end];
        let after = &rest[end + 1..];
        let port = if let Some(p) = after.strip_prefix(':') {
            p.parse::<u16>().ok()?
        } else {
            default_port
        };
        return Some((host.to_string(), port));
    }
    if let Some((h, p)) = trimmed.rsplit_once(':')
        && let Ok(port) = p.parse::<u16>()
    {
        return Some((h.to_string(), port));
    }
    if !trimmed.is_empty() {
        Some((trimmed.to_string(), default_port))
    } else {
        None
    }
}

async fn connect_target(
    upstream: &BridgeUpstream,
    target_host: &str,
    target_port: u16,
) -> Result<TcpStream, String> {
    if is_loopback_host(target_host) {
        return TcpStream::connect((target_host, target_port))
            .await
            .map_err(|e| format!("direct loopback connect failed: {e}"));
    }

    match upstream {
        BridgeUpstream::FailedClosed => {
            Err("proxy misconfigured; failing closed".to_string())
        }
        BridgeUpstream::Direct => TcpStream::connect((target_host, target_port))
            .await
            .map_err(|e| format!("direct connect failed: {e}")),
        BridgeUpstream::Socks5h {
            host,
            port,
            username,
            password,
            onion_only,
        } => {
            if *onion_only && !target_host.to_ascii_lowercase().ends_with(".onion") {
                return TcpStream::connect((target_host, target_port))
                    .await
                    .map_err(|e| format!("direct clearnet connect failed: {e}"));
            }
            connect_via_socks5h(
                host,
                *port,
                username.as_deref(),
                password.as_deref(),
                target_host,
                target_port,
            )
            .await
        }
        BridgeUpstream::UpstreamHttp(_) => {
            Err("unexpected bridge traffic for direct HTTP upstream".to_string())
        }
    }
}

/// Minimal RFC 1928 + RFC 1929 SOCKS5h client (`ATYP=0x03` remote domain resolution).
async fn connect_via_socks5h(
    proxy_host: &str,
    proxy_port: u16,
    username: Option<&str>,
    password: Option<&str>,
    target_host: &str,
    target_port: u16,
) -> Result<TcpStream, String> {
    let mut stream = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        TcpStream::connect((proxy_host, proxy_port)),
    )
    .await
    .map_err(|_| "SOCKS5 connect timeout".to_string())?
    .map_err(|e| format!("SOCKS5 connect error: {e}"))?;
    let _ = stream.set_nodelay(true);

    let has_auth = username.is_some();
    if has_auth {
        stream
            .write_all(&[0x05, 0x02, 0x00, 0x02])
            .await
            .map_err(|e| format!("SOCKS5 greeting write: {e}"))?;
    } else {
        stream
            .write_all(&[0x05, 0x01, 0x00])
            .await
            .map_err(|e| format!("SOCKS5 greeting write: {e}"))?;
    }

    let mut resp = [0u8; 2];
    stream
        .read_exact(&mut resp)
        .await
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
            stream
                .write_all(&auth)
                .await
                .map_err(|e| format!("SOCKS5 auth write: {e}"))?;
            let mut auth_resp = [0u8; 2];
            stream
                .read_exact(&mut auth_resp)
                .await
                .map_err(|e| format!("SOCKS5 auth read: {e}"))?;
            if auth_resp[1] != 0x00 {
                return Err("SOCKS5 authentication failed".to_string());
            }
        }
        other => return Err(format!("SOCKS5 unsupported auth method 0x{other:02x}")),
    }

    let host_bytes = target_host.as_bytes();
    if host_bytes.len() > 255 {
        return Err("target hostname exceeds 255 bytes".to_string());
    }
    let mut req = Vec::with_capacity(7 + host_bytes.len());
    req.extend_from_slice(&[0x05, 0x01, 0x00, 0x03, host_bytes.len() as u8]);
    req.extend_from_slice(host_bytes);
    req.extend_from_slice(&target_port.to_be_bytes());
    stream
        .write_all(&req)
        .await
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
            stream
                .read_exact(&mut skip)
                .await
                .map_err(|e| format!("SOCKS5 IPv4 reply read: {e}"))?;
        }
        0x03 => {
            let mut len = [0u8; 1];
            stream
                .read_exact(&mut len)
                .await
                .map_err(|e| format!("SOCKS5 domain len read: {e}"))?;
            let mut skip = vec![0u8; len[0] as usize + 2];
            stream
                .read_exact(&mut skip)
                .await
                .map_err(|e| format!("SOCKS5 domain reply read: {e}"))?;
        }
        0x04 => {
            let mut skip = [0u8; 18];
            stream
                .read_exact(&mut skip)
                .await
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
        BridgeUpstream::Socks5h { .. } => match ensure_bridge_started() {
            Some(addr) => Some(format!("http://{addr}")),
            // Fail closed if the local bridge cannot bind.
            None => Some("http://127.0.0.1:1".to_string()),
        },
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
        BridgeUpstream::Socks5h { .. } => bridge_addr_state()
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
}
