use std::cell::UnsafeCell;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};

use tokio::sync::{mpsc, oneshot};

use super::AudioDeviceInfo;

const SAMPLE_RATE: u32 = 48000;
const OPUS_FRAME_SIZE: usize = 960;
const AUDIO_BITRATE_BPS: u32 = 64_000;
const QUIC_KEEP_ALIVE_SECS: u64 = 5;
const QUIC_MAX_IDLE_TIMEOUT_SECS: u64 = 30;
const QUIC_MAX_CONCURRENT_UNI_STREAMS: u32 = 1024;
const MAX_DECODE_SAMPLES: usize = 5760;
/// MoQ room JWT nominal lifetime in seconds (600s).
pub const MOQ_JWT_TTL_SECS: u64 = 600;
/// Proactive JWT refresh / session recycle interval in seconds (540s for a 600s TTL).
pub const MOQ_JWT_PROACTIVE_REFRESH_SECS: u64 = 540;
/// Consecutive stalled decoded-frame window (in milliseconds) that triggers an
/// automatic audio-cliff reconnect while connected (`> 3s`).
pub const AUDIO_CLIFF_STALL_MS: f64 = 3_000.0;
/// Playback latency cap, in samples (0.5 s at 48 kHz): audio buffered
/// beyond this is dropped from the front by the output callback.
const RING_BUFFER_MAX_SAMPLES: usize = 24000;
/// `start_publishing` without a MoQ track to publish into.
const NO_TRACK_ERROR: &str = "No track available";
/// Duration of one Opus frame (960 samples @ 48 kHz) in microseconds.
const FRAME_DURATION_US: u64 = 20_000;
/// Number of consecutive Opus frames packed into a single moq-lite group
/// (= one QUIC uni-stream). The first frame in a group opens the stream;
/// `finish()` FINs it.
///
/// **Production value = 50** (≈ 1 s of audio per group → 1 stream/sec).
/// The nostrnests production relay's per-subscriber forward pipeline
/// sustains ≈ 40 streams/sec; at one frame per group (50 streams/sec) it
/// stops forwarding to a subscriber entirely after 6–14 s of sustained
/// speech. Two-phone field tests on the same relay additionally showed
/// smaller batches (5/10) hitting a separate listener-side cliff after
/// ~13-16 s, while 50 has headroom; the reference listener's production
/// build ships 50. Its cross-stack interop harness against a local
/// `moq-relay 0.10.25` needed ≤5 — a regime this app does not target by
/// default. Trade-off: a late
/// joiner waits ≤ 1 group boundary (1 s) for their first frame, and a
/// stream RST loses ≤ 1 s of audio.
const FRAMES_PER_GROUP: usize = 50;

/// Build the informative `"catalog.json"` payload matching `public/moq-nest.js`
/// so external MoQ watchers can discover the native Opus audio track.
fn build_catalog_json_bytes() -> Vec<u8> {
    format!(
        r#"{{"audio":{{"renditions":{{"audio/data":{{"codec":"opus","sampleRate":{},"numberOfChannels":1,"bitrate":{},"container":{{"kind":"legacy"}}}}}}}}}}"#,
        SAMPLE_RATE, AUDIO_BITRATE_BPS
    )
    .into_bytes()
}

fn is_public_ipv4(addr: &std::net::Ipv4Addr) -> bool {
    let o = addr.octets();
    if o[0] == 0
        || addr.is_private()
        || addr.is_loopback()
        || addr.is_link_local()
        || addr.is_broadcast()
        || addr.is_multicast()
        || addr.is_documentation()
        || (o[0] == 100 && (o[1] & 0xc0) == 64) // CGNAT 100.64.0.0/10
        || (o[0] == 192 && o[1] == 0 && o[2] == 0) // IETF protocol assignments
        || (o[0] == 198 && (o[1] & 0xfe) == 18) // Benchmarking 198.18.0.0/15
        || o[0] >= 240 // Reserved / Class E
    {
        return false;
    }
    true
}

fn is_public_ipv6(addr: &std::net::Ipv6Addr) -> bool {
    if let Some(v4) = addr.to_ipv4_mapped() {
        return is_public_ipv4(&v4);
    }
    let s = addr.segments();
    // Deprecated IPv4-compatible IPv6 (`::a.b.c.d`)
    if s[0] == 0 && s[1] == 0 && s[2] == 0 && s[3] == 0 && s[4] == 0 && s[5] == 0 {
        return false;
    }
    // Well-known NAT64 prefix (`64:ff9b::/96`)
    if s[0] == 0x0064 && s[1] == 0xff9b && s[2] == 0 && s[3] == 0 && s[4] == 0 && s[5] == 0 {
        let v4 = std::net::Ipv4Addr::new(
            (s[6] >> 8) as u8,
            (s[6] & 0xff) as u8,
            (s[7] >> 8) as u8,
            (s[7] & 0xff) as u8,
        );
        return is_public_ipv4(&v4);
    }
    if addr.is_unspecified()
        || addr.is_loopback()
        || addr.is_multicast()
        || (s[0] & 0xfe00) == 0xfc00 // Unique local (ULA) fc00::/7
        || (s[0] & 0xffc0) == 0xfe80 // Link-local fe80::/10
        || (s[0] & 0xffc0) == 0xfec0 // Site-local fec0::/10
        || (s[0] == 0x2001 && s[1] == 0x0db8) // Documentation 2001:db8::/32
    {
        return false;
    }
    true
}

fn is_public_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => is_public_ipv4(&v4),
        std::net::IpAddr::V6(v6) => is_public_ipv6(&v6),
    }
}

fn is_public_hostname(host: &str) -> bool {
    let trimmed = host.trim().trim_end_matches('.');
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower == "localhost"
        || lower.ends_with(".localhost")
        || lower.ends_with(".local")
        || lower.ends_with(".internal")
        || lower.ends_with(".lan")
        || lower.ends_with(".home.arpa")
        || lower.ends_with(".localdomain")
    {
        return false;
    }
    // Reject single-label intranet hostnames.
    lower.contains('.')
}

/// Validate that a Nests MoQ relay URL is an `https://` endpoint on a public
/// host with no embedded credentials.
fn validate_public_https_url(raw: &str) -> Result<url::Url, String> {
    let url = url::Url::parse(raw.trim()).map_err(|e| format!("Invalid URL: {}", e))?;
    if url.scheme() != "https" {
        return Err("Relay URL must use https://".to_string());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Relay URL must not contain embedded credentials".to_string());
    }
    let host_ok = match url.host() {
        Some(url::Host::Domain(domain)) => is_public_hostname(domain),
        Some(url::Host::Ipv4(v4)) => is_public_ipv4(&v4),
        Some(url::Host::Ipv6(v6)) => is_public_ipv6(&v6),
        None => false,
    };
    if !host_ok {
        return Err("Relay URL host must be a public address".to_string());
    }
    Ok(url)
}

/// Fail-closed SSRF gate on resolved DNS addresses: every returned IP must be
/// globally routable before any QUIC socket connects to a pinned address.
fn validate_resolved_addrs(
    addrs: Vec<std::net::SocketAddr>,
) -> Result<Vec<std::net::SocketAddr>, String> {
    if addrs.is_empty() {
        return Err("Relay host resolved to no addresses".to_string());
    }
    for addr in &addrs {
        if !is_public_ip(addr.ip()) {
            return Err(format!(
                "Blocked non-public relay IP address: {}",
                addr.ip()
            ));
        }
    }
    Ok(addrs)
}

async fn resolve_public_relay_addrs(
    url: &url::Url,
) -> Result<(String, Vec<std::net::SocketAddr>), String> {
    let port = url.port().unwrap_or(443);
    match url
        .host()
        .ok_or_else(|| "Relay URL missing host".to_string())?
    {
        url::Host::Domain(domain) => {
            let host = domain.to_string();
            let host_for_lookup = host.clone();
            let addrs = tokio::task::spawn_blocking(move || {
                use std::net::ToSocketAddrs;
                (host_for_lookup.as_str(), port)
                    .to_socket_addrs()
                    .map(|iter| iter.collect::<Vec<_>>())
            })
            .await
            .map_err(|e| format!("DNS resolution task failed: {}", e))?
            .map_err(|e| format!("DNS lookup failed for {}: {}", host, e))?;
            let validated = validate_resolved_addrs(addrs)?;
            Ok((host, validated))
        }
        url::Host::Ipv4(ip) => {
            let ip_addr = std::net::IpAddr::V4(ip);
            if !is_public_ip(ip_addr) {
                return Err(format!("Blocked non-public relay IP address: {}", ip_addr));
            }
            Ok((
                ip.to_string(),
                vec![std::net::SocketAddr::new(ip_addr, port)],
            ))
        }
        url::Host::Ipv6(ip) => {
            let ip_addr = std::net::IpAddr::V6(ip);
            if !is_public_ip(ip_addr) {
                return Err(format!("Blocked non-public relay IP address: {}", ip_addr));
            }
            Ok((
                ip.to_string(),
                vec![std::net::SocketAddr::new(ip_addr, port)],
            ))
        }
    }
}

fn load_certs_from_pem_file(
    path: &std::path::Path,
    roots: &mut web_transport_quinn::quinn::rustls::RootCertStore,
) {
    use web_transport_quinn::quinn::rustls::pki_types::pem::PemObject;
    use web_transport_quinn::quinn::rustls::pki_types::CertificateDer;
    if let Ok(iter) = CertificateDer::pem_file_iter(path) {
        for cert in iter.flatten() {
            let _ = roots.add(cert);
        }
    }
}

fn load_certs_from_dir(
    dir: &std::path::Path,
    roots: &mut web_transport_quinn::quinn::rustls::RootCertStore,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() {
            load_certs_from_pem_file(&path, roots);
        }
    }
}

fn load_system_root_certs() -> Result<web_transport_quinn::quinn::rustls::RootCertStore, String> {
    let mut roots = web_transport_quinn::quinn::rustls::RootCertStore::empty();

    // Respect standard OpenSSL env overrides first when present.
    if let Some(cert_file) = std::env::var_os("SSL_CERT_FILE") {
        load_certs_from_pem_file(std::path::Path::new(&cert_file), &mut roots);
    }
    if let Some(cert_dirs) = std::env::var_os("SSL_CERT_DIR") {
        for dir in std::env::split_paths(&cert_dirs) {
            load_certs_from_dir(&dir, &mut roots);
        }
    }

    if roots.is_empty() {
        // Standard Linux, Android (7–15+), and macOS CA bundles/directories.
        const CA_FILES: &[&str] = &[
            "/etc/ssl/certs/ca-certificates.crt",
            "/etc/pki/tls/certs/ca-bundle.crt",
            "/etc/ssl/ca-bundle.pem",
            "/etc/pki/tls/cacert.pem",
            "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
            "/etc/ssl/cert.pem",
            "/var/lib/ca-certificates/ca-bundle.pem",
        ];
        for file in CA_FILES {
            let path = std::path::Path::new(file);
            if path.is_file() {
                load_certs_from_pem_file(path, &mut roots);
                if !roots.is_empty() {
                    break;
                }
            }
        }
    }

    if roots.is_empty() {
        const CA_DIRS: &[&str] = &[
            "/apex/com.android.conscrypt/cacerts",
            "/system/etc/security/cacerts",
            "/etc/ssl/certs",
            "/etc/pki/tls/certs",
        ];
        for dir in CA_DIRS {
            let path = std::path::Path::new(dir);
            if path.is_dir() {
                load_certs_from_dir(path, &mut roots);
            }
        }
    }

    if roots.is_empty() {
        return Err("No system root CA certificates found for WebTransport TLS".to_string());
    }
    Ok(roots)
}

fn build_quic_transport_config() -> Result<web_transport_quinn::quinn::TransportConfig, String> {
    let mut transport = web_transport_quinn::quinn::TransportConfig::default();
    let max_idle_timeout: web_transport_quinn::quinn::IdleTimeout =
        std::time::Duration::from_secs(QUIC_MAX_IDLE_TIMEOUT_SECS)
            .try_into()
            .map_err(|e| format!("QUIC idle timeout config failed: {}", e))?;
    transport
        .keep_alive_interval(Some(std::time::Duration::from_secs(QUIC_KEEP_ALIVE_SECS)))
        .max_idle_timeout(Some(max_idle_timeout))
        .mtu_discovery_config(None)
        .max_concurrent_uni_streams(QUIC_MAX_CONCURRENT_UNI_STREAMS.into());
    Ok(transport)
}

fn build_quic_client_config() -> Result<web_transport_quinn::quinn::ClientConfig, String> {
    let roots = load_system_root_certs()?;
    let provider = web_transport_quinn::crypto::default_provider();
    let mut tls_config = web_transport_quinn::quinn::rustls::ClientConfig::builder_with_provider(
        provider,
    )
    .with_protocol_versions(&[&web_transport_quinn::quinn::rustls::version::TLS13])
    .map_err(|e| format!("TLS protocol config failed: {}", e))?
    .with_root_certificates(roots)
    .with_no_client_auth();
    // HTTP/3 ALPN for WebTransport over QUIC; `moq-lite` protocol versions are
    // negotiated via WebTransport `WT-Available-Protocols` on `ConnectRequest`.
    tls_config.alpn_protocols = vec![web_transport_quinn::ALPN.as_bytes().to_vec()];

    let quic_crypto =
        web_transport_quinn::quinn::crypto::rustls::QuicClientConfig::try_from(tls_config)
            .map_err(|e| format!("QUIC TLS config failed: {}", e))?;
    let mut client_config = web_transport_quinn::quinn::ClientConfig::new(Arc::new(quic_crypto));

    let transport = build_quic_transport_config()?;
    client_config.transport_config(Arc::new(transport));

    Ok(client_config)
}

fn build_webtransport_connect_request(
    url: url::Url,
) -> web_transport_quinn::proto::ConnectRequest {
    web_transport_quinn::proto::ConnectRequest::new(url)
        .with_protocols(moq_lite::ALPNS.iter().map(|s| (*s).to_string()))
}

async fn dial_pinned_webtransport(
    url: url::Url,
) -> Result<
    (
        web_transport_quinn::quinn::Endpoint,
        web_transport_quinn::Session,
    ),
    String,
> {
    let (sni_host, addrs) = resolve_public_relay_addrs(&url).await?;
    let client_config = build_quic_client_config()?;
    let connect_req = build_webtransport_connect_request(url);

    let mut last_err = String::from("No verified public relay addresses reachable");
    for addr in addrs {
        let bind_addr = if addr.is_ipv6() {
            std::net::SocketAddr::new(std::net::IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED), 0)
        } else {
            std::net::SocketAddr::new(std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED), 0)
        };
        let endpoint = match web_transport_quinn::quinn::Endpoint::client(bind_addr) {
            Ok(ep) => ep,
            Err(e) => {
                last_err = format!("QUIC endpoint bind failed for {}: {}", addr, e);
                continue;
            }
        };
        let connecting = match endpoint.connect_with(client_config.clone(), addr, &sni_host) {
            Ok(c) => c,
            Err(e) => {
                endpoint.close(0u32.into(), b"connect_failed");
                last_err = format!("QUIC connect init failed for {}: {}", addr, e);
                continue;
            }
        };
        let quic_conn = match connecting.await {
            Ok(conn) => conn,
            Err(e) => {
                endpoint.close(0u32.into(), b"handshake_failed");
                last_err = format!("QUIC handshake failed for {}: {}", addr, e);
                continue;
            }
        };
        match web_transport_quinn::Session::connect(quic_conn, connect_req.clone()).await {
            Ok(wt_session) => return Ok((endpoint, wt_session)),
            Err(e) => {
                endpoint.close(0u32.into(), b"wt_connect_failed");
                last_err = format!("WebTransport connect failed: {}", e);
            }
        }
    }
    Err(last_err)
}

/// Encode a value as an RFC 9000 §16 QUIC varint (2-bit length prefix:
/// `<64`→1B, `<2^14`→2B, `<2^30`→4B, else 8B).
///
/// Nests audio frames use this as the `timestamp_us` container prefix —
/// the kixelated/moq `hang` "legacy" container layout is
/// `varint(timestamp_us) ++ raw_opus_packet` per frame
/// (`rs/hang/src/container/frame.rs`). Every speaker in the ecosystem
/// (nostr.blue web among them) emits it; listeners (including
/// WebCodecs-based web watchers, which schedule playback off the
/// timestamp) depend on it being present.
fn encode_quic_varint(v: u64) -> Vec<u8> {
    if v < 64 {
        vec![v as u8]
    } else if v < (1 << 14) {
        vec![0x40 | (v >> 8) as u8, v as u8]
    } else if v < (1 << 30) {
        vec![
            0x80 | (v >> 24) as u8,
            (v >> 16) as u8,
            (v >> 8) as u8,
            v as u8,
        ]
    } else {
        vec![
            0xC0 | (v >> 56) as u8,
            (v >> 48) as u8,
            (v >> 40) as u8,
            (v >> 32) as u8,
            (v >> 24) as u8,
            (v >> 16) as u8,
            (v >> 8) as u8,
            v as u8,
        ]
    }
}

/// Strip the leading RFC 9000 §16 varint from a nest audio frame, returning
/// the bare Opus payload, following the reference listener's
/// legacy-prefix stripper: the varint length is
/// encoded in the top 2 bits of the first byte (`00`→1, `01`→2, `10`→4,
/// `11`→8 bytes). Returns the frame unchanged when the varint header would
/// overrun the payload (malformed frame — surface upstream rather than
/// silently mask).
fn strip_quic_varint_prefix(frame: &[u8]) -> &[u8] {
    if frame.is_empty() {
        return frame;
    }
    let tag = (frame[0] >> 6) & 0x3;
    let varint_len = 1usize << tag;
    if frame.len() < varint_len {
        return frame;
    }
    &frame[varint_len..]
}

/// Safe RAII wrapper around pure-Rust `unsafe-libopus` (BSD-3-Clause) eliminating
/// native C `libopus` / `cmake` toolchain dependencies across Linux, macOS, Windows,
/// and Android NDK builds.
mod opus_codec {
    use std::fmt;
    use std::ptr::NonNull;
    use unsafe_libopus::{
        OPUS_ALLOC_FAIL, OPUS_APPLICATION_AUDIO, OPUS_BAD_ARG, OPUS_BUFFER_TOO_SMALL,
        OPUS_INTERNAL_ERROR, OPUS_INVALID_PACKET, OPUS_INVALID_STATE, OPUS_OK,
        OPUS_SET_BITRATE_REQUEST, OPUS_SET_SIGNAL_REQUEST, OPUS_SIGNAL_VOICE,
        OPUS_UNIMPLEMENTED, OpusDecoder, OpusEncoder, opus_decode_float, opus_decoder_create,
        opus_decoder_destroy, opus_encode_float, opus_encoder_create, opus_encoder_ctl,
        opus_encoder_destroy,
    };

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) struct OpusError(pub(super) i32);

    impl fmt::Display for OpusError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            let label = match self.0 {
                OPUS_BAD_ARG => "invalid argument",
                OPUS_BUFFER_TOO_SMALL => "output buffer too small",
                OPUS_INTERNAL_ERROR => "internal error",
                OPUS_INVALID_PACKET => "invalid packet",
                OPUS_UNIMPLEMENTED => "unimplemented",
                OPUS_INVALID_STATE => "invalid state",
                OPUS_ALLOC_FAIL => "memory allocation failed",
                _ => return write!(f, "opus error ({})", self.0),
            };
            write!(f, "opus {label} ({})", self.0)
        }
    }

    impl std::error::Error for OpusError {}

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum Channels {
        Mono = 1,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum Application {
        Audio = OPUS_APPLICATION_AUDIO as isize,
    }

    pub(super) struct Encoder {
        ptr: NonNull<OpusEncoder>,
        channels: usize,
    }

    // SAFETY: `OpusEncoder` owns its heap allocation exclusively and uses no thread-local state.
    unsafe impl Send for Encoder {}

    impl Encoder {
        pub(super) fn new(
            sample_rate: u32,
            channels: Channels,
            application: Application,
        ) -> Result<Self, OpusError> {
            let fs = i32::try_from(sample_rate).map_err(|_| OpusError(OPUS_BAD_ARG))?;
            let ch = channels as i32;
            let app = application as i32;
            let mut err: i32 = OPUS_OK;
            // SAFETY: `opus_encoder_create` writes status to `err` and returns an owned
            // heap pointer on success or null on failure.
            let raw = unsafe { opus_encoder_create(fs, ch, app, &mut err) };
            if err != OPUS_OK {
                if !raw.is_null() {
                    // SAFETY: Non-null pointer returned by `opus_encoder_create`.
                    unsafe { opus_encoder_destroy(raw) };
                }
                return Err(OpusError(err));
            }
            let ptr = NonNull::new(raw).ok_or(OpusError(OPUS_ALLOC_FAIL))?;
            Ok(Self {
                ptr,
                channels: channels as usize,
            })
        }

        pub(super) fn set_bitrate(&mut self, bitrate_bps: u32) -> Result<(), OpusError> {
            let bps = i32::try_from(bitrate_bps).map_err(|_| OpusError(OPUS_BAD_ARG))?;
            // SAFETY: `self.ptr` is uniquely borrowed and `OPUS_SET_BITRATE_REQUEST` expects an `i32`.
            let rc = unsafe { opus_encoder_ctl!(self.ptr.as_ptr(), OPUS_SET_BITRATE_REQUEST, bps) };
            if rc == OPUS_OK {
                Ok(())
            } else {
                Err(OpusError(rc))
            }
        }

        pub(super) fn set_signal_voice(&mut self) -> Result<(), OpusError> {
            // SAFETY: `self.ptr` is uniquely borrowed and `OPUS_SET_SIGNAL_REQUEST` expects an `i32`.
            let rc = unsafe {
                opus_encoder_ctl!(
                    self.ptr.as_ptr(),
                    OPUS_SET_SIGNAL_REQUEST,
                    OPUS_SIGNAL_VOICE
                )
            };
            if rc == OPUS_OK {
                Ok(())
            } else {
                Err(OpusError(rc))
            }
        }

        pub(super) fn encode_float(
            &mut self,
            pcm: &[f32],
            output: &mut [u8],
        ) -> Result<usize, OpusError> {
            if pcm.is_empty() || !pcm.len().is_multiple_of(self.channels) || output.is_empty() {
                return Err(OpusError(OPUS_BAD_ARG));
            }
            let frame_size = i32::try_from(pcm.len() / self.channels)
                .map_err(|_| OpusError(OPUS_BAD_ARG))?;
            let max_bytes = i32::try_from(output.len()).map_err(|_| OpusError(OPUS_BAD_ARG))?;
            // SAFETY: `pcm` contains `frame_size * self.channels` readable `f32` samples and
            // `output` contains `max_bytes` writable bytes; `self.ptr` is uniquely borrowed.
            let rc = unsafe {
                opus_encode_float(
                    self.ptr.as_ptr(),
                    pcm.as_ptr(),
                    frame_size,
                    output.as_mut_ptr(),
                    max_bytes,
                )
            };
            if rc < 0 {
                Err(OpusError(rc))
            } else {
                Ok(rc as usize)
            }
        }
    }

    impl Drop for Encoder {
        fn drop(&mut self) {
            // SAFETY: `self.ptr` was allocated by `opus_encoder_create` and is freed once.
            unsafe { opus_encoder_destroy(self.ptr.as_ptr()) };
        }
    }

    pub(super) struct Decoder {
        ptr: NonNull<OpusDecoder>,
        channels: usize,
    }

    // SAFETY: `OpusDecoder` owns its heap allocation exclusively and uses no thread-local state.
    unsafe impl Send for Decoder {}

    impl Decoder {
        pub(super) fn new(sample_rate: u32, channels: Channels) -> Result<Self, OpusError> {
            let fs = i32::try_from(sample_rate).map_err(|_| OpusError(OPUS_BAD_ARG))?;
            let ch = channels as i32;
            let mut err: i32 = OPUS_OK;
            // SAFETY: `opus_decoder_create` writes status to `err` and returns an owned
            // heap pointer on success or null on failure.
            let raw = unsafe { opus_decoder_create(fs, ch, &mut err) };
            if err != OPUS_OK {
                if !raw.is_null() {
                    // SAFETY: Non-null pointer returned by `opus_decoder_create`.
                    unsafe { opus_decoder_destroy(raw) };
                }
                return Err(OpusError(err));
            }
            let ptr = NonNull::new(raw).ok_or(OpusError(OPUS_ALLOC_FAIL))?;
            Ok(Self {
                ptr,
                channels: channels as usize,
            })
        }

        pub(super) fn decode_float(
            &mut self,
            packet: &[u8],
            output: &mut [f32],
            fec: bool,
        ) -> Result<usize, OpusError> {
            if packet.is_empty() {
                return Err(OpusError(OPUS_INVALID_PACKET));
            }
            if output.is_empty() || !output.len().is_multiple_of(self.channels) {
                return Err(OpusError(OPUS_BAD_ARG));
            }
            let frame_size = i32::try_from(output.len() / self.channels)
                .map_err(|_| OpusError(OPUS_BAD_ARG))?;
            let data_len = i32::try_from(packet.len()).map_err(|_| OpusError(OPUS_BAD_ARG))?;
            // SAFETY: `packet` is readable for `data_len` bytes, `output` is writable for
            // `frame_size * self.channels` `f32` samples, and `self.ptr` is uniquely borrowed.
            let rc = unsafe {
                opus_decode_float(
                    self.ptr.as_ptr(),
                    packet.as_ptr(),
                    data_len,
                    output.as_mut_ptr(),
                    frame_size,
                    i32::from(fec),
                )
            };
            if rc < 0 {
                Err(OpusError(rc))
            } else {
                Ok((rc as usize).saturating_mul(self.channels))
            }
        }
    }

    impl Drop for Decoder {
        fn drop(&mut self) {
            // SAFETY: `self.ptr` was allocated by `opus_decoder_create` and is freed once.
            unsafe { opus_decoder_destroy(self.ptr.as_ptr()) };
        }
    }
}

/// Both-attempts-failed error from [`decode_with_fallback`]: records why
/// each wire interpretation was rejected so the drop warning says which
/// one (or both) failed.
#[derive(Debug)]
struct FrameDecodeError {
    /// Decoding the varint-stripped payload (the conforming
    /// `varint(ts) ++ opus_packet` wire format) failed with this.
    stripped: opus_codec::OpusError,
    /// Decoding the raw frame bytes (bare-Opus publisher fallback) failed
    /// with this; `None` when the retry was skipped because nothing was
    /// stripped (the bare interpretation is byte-identical to the first
    /// attempt).
    bare: Option<opus_codec::OpusError>,
}

impl std::fmt::Display for FrameDecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.bare {
            Some(bare) => {
                write!(f, "stripped: {stripped}, bare: {bare}", stripped = self.stripped)
            }
            None => write!(f, "unstripped: {}", self.stripped),
        }
    }
}

/// Decode one received nest-audio frame, tolerating both wire formats seen
/// in the wild: the conforming `varint(timestamp_us) ++ opus_packet`
/// layout (every current speaker) and bare Opus packets published by
/// older nostr.blue desktop builds — whose TOC byte the varint stripper
/// eats, corrupting the stripped interpretation.
///
/// The stripped payload is tried first (the success path is unchanged);
/// only on its error is the ORIGINAL frame decoded as a fallback.
/// libopus rejects invalid packets without advancing decoder state, so
/// the double attempt in one iteration is state-safe. The frame is
/// dropped only when both interpretations fail.
fn decode_with_fallback(
    decoder: &mut opus_codec::Decoder,
    frame: &[u8],
    output: &mut [f32],
) -> Result<usize, FrameDecodeError> {
    let stripped = strip_quic_varint_prefix(frame);
    match decoder.decode_float(stripped, output, false) {
        Ok(len) => Ok(len),
        // Nothing was stripped: the "bare" retry would decode the exact
        // same bytes — don't attempt it twice.
        Err(stripped_err) if stripped.len() == frame.len() => Err(FrameDecodeError {
            stripped: stripped_err,
            bare: None,
        }),
        Err(stripped_err) => match decoder.decode_float(frame, output, false) {
            Ok(len) => Ok(len),
            Err(bare_err) => Err(FrameDecodeError {
                stripped: stripped_err,
                bare: Some(bare_err),
            }),
        },
    }
}

/// Pure group-pacing decision used by the encoding thread: tracks how many
/// frames have been written to the currently-open moq-lite group and reports
/// when the group is full and must be FIN'd. Extracted so the batching
/// behavior is unit-testable without cpal/moq.
#[derive(Debug, Default)]
struct GroupPacer {
    frames_in_group: usize,
}

impl GroupPacer {
    /// Record one written frame; returns `true` when the group just reached
    /// [`FRAMES_PER_GROUP`] and must be finished.
    fn on_frame_written(&mut self) -> bool {
        self.frames_in_group += 1;
        if self.frames_in_group >= FRAMES_PER_GROUP {
            self.frames_in_group = 0;
            true
        } else {
            false
        }
    }

    /// Reset after an out-of-band group close (mute edge, publisher swap).
    fn reset(&mut self) {
        self.frames_in_group = 0;
    }
}

/// Acoustic effect classes attached to an Android `VOICE_COMMUNICATION` capture
/// session (`AcousticEchoCanceler`, `NoiseSuppressor`, `AutomaticGainControl`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcousticEffectKind {
    Aec,
    Ns,
    Agc,
}

/// Explicit teardown lifecycle controller ensuring attached Android acoustic
/// effects (`AEC` / `NS` / `AGC`) are ALWAYS released in reverse order BEFORE
/// the underlying capture stream / `AudioRecord` is dropped or released.
#[derive(Debug, Default)]
struct CaptureAcousticEffects {
    attached: Vec<AcousticEffectKind>,
    released_before_capture: bool,
}

impl CaptureAcousticEffects {
    fn attach_android_voice_effects(&mut self) {
        self.attached.clear();
        self.released_before_capture = false;
        #[cfg(target_os = "android")]
        {
            self.attached.extend_from_slice(&[
                AcousticEffectKind::Aec,
                AcousticEffectKind::Ns,
                AcousticEffectKind::Agc,
            ]);
        }
    }

    /// Release all attached acoustic effects strictly before the capture
    /// stream / `AudioRecord` is released, returning the release order.
    fn release_before_capture_drop(&mut self) -> Vec<AcousticEffectKind> {
        let mut order = Vec::with_capacity(self.attached.len());
        while let Some(effect) = self.attached.pop() {
            order.push(effect);
        }
        self.released_before_capture = true;
        order
    }
}

impl Drop for CaptureAcousticEffects {
    fn drop(&mut self) {
        if !self.released_before_capture && !self.attached.is_empty() {
            let released = self.release_before_capture_drop();
            log::debug!(
                "Nests: released {} capture acoustic effect(s) during drop before AudioRecord teardown",
                released.len()
            );
        }
    }
}

/// Pure proactive JWT refresh tracker for MoQ sessions with a 600s JWT TTL:
/// signals refresh/recycle once `>= 540s` have elapsed since connection.
#[derive(Debug, Default, Clone)]
struct JwtRefreshTracker {
    connected_at_ms: Option<f64>,
    refresh_triggered: bool,
}

impl JwtRefreshTracker {
    fn on_connected(&mut self, now_ms: f64) {
        self.connected_at_ms = Some(now_ms);
        self.refresh_triggered = false;
    }

    fn on_disconnected(&mut self) {
        self.connected_at_ms = None;
        self.refresh_triggered = false;
    }

    /// Returns `true` on the transition where elapsed connection time reaches
    /// [`MOQ_JWT_PROACTIVE_REFRESH_SECS`] (540s).
    fn poll_refresh_due(&mut self, now_ms: f64) -> bool {
        let Some(connected_at) = self.connected_at_ms else {
            return false;
        };
        if self.refresh_triggered {
            return false;
        }
        let elapsed_ms = (now_ms - connected_at).max(0.0);
        if elapsed_ms >= (MOQ_JWT_PROACTIVE_REFRESH_SECS as f64) * 1000.0 {
            self.refresh_triggered = true;
            true
        } else {
            false
        }
    }
}

/// Pure audio-cliff detector: while connected and subscribed to at least one
/// remote speaker that has produced decoded frames, detects `> 3s`
/// ([`AUDIO_CLIFF_STALL_MS`]) of consecutive stalled decoded frames and signals
/// a session reconnect.
#[derive(Debug, Default, Clone)]
struct AudioCliffDetector {
    cliff_triggered: bool,
}

impl AudioCliffDetector {
    fn reset(&mut self) {
        self.cliff_triggered = false;
    }

    /// Evaluate subscribed speaker timestamps against `now_ms`. Returns `true`
    /// once when all subscribed speakers with prior decoded frames have stalled
    /// strictly beyond [`AUDIO_CLIFF_STALL_MS`] (`> 3000 ms`).
    fn poll_stalled(
        &mut self,
        is_connected: bool,
        subscribed_pubkeys: &HashSet<String>,
        last_frame_ms: &HashMap<String, f64>,
        now_ms: f64,
    ) -> bool {
        if !is_connected || subscribed_pubkeys.is_empty() {
            self.cliff_triggered = false;
            return false;
        }
        let mut latest_decoded_ms: Option<f64> = None;
        for pk in subscribed_pubkeys {
            if let Some(&ts) = last_frame_ms.get(pk) {
                latest_decoded_ms = Some(match latest_decoded_ms {
                    Some(prev) => prev.max(ts),
                    None => ts,
                });
            }
        }
        let Some(latest) = latest_decoded_ms else {
            // No frames decoded yet for any subscribed speaker; still warming up.
            return false;
        };
        let stall_ms = (now_ms - latest).max(0.0);
        if stall_ms > AUDIO_CLIFF_STALL_MS {
            if !self.cliff_triggered {
                self.cliff_triggered = true;
                return true;
            }
            false
        } else {
            self.cliff_triggered = false;
            false
        }
    }
}

/// Whether the native engine may open the microphone right now. Pure, so
/// the mute rule is unit-testable without cpal.
///
/// The rule is fail-closed: the input device is never opened while muted —
/// a muted speaker does not merely drop the frames, the microphone is not
/// touched at all — and it is opened only for an armed publisher (`StartPublishing`
/// was accepted), at most once. A speaker who starts muted gets their input
/// stream from the first unmute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MicDecision {
    OpenInput,
    KeepClosed,
}

fn decide_open_input(is_muted: bool, armed: bool, input_stream_open: bool) -> MicDecision {
    if is_muted || !armed || input_stream_open {
        MicDecision::KeepClosed
    } else {
        MicDecision::OpenInput
    }
}

/// What `do_start_publishing` does before touching the capture device.
/// Pure, so the ordering is unit-testable without cpal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PublishStart {
    /// Not connected to a track: an error, and the microphone stays closed.
    MissingTrack,
    /// Armed with a track, but muted: the first unmute opens the input.
    KeepMicClosed,
    /// Open the input and start encoding.
    OpenInput,
}

/// The track is checked FIRST: without one there is nothing to publish into,
/// and the capture device must never be opened to find that out.
fn decide_publish_start(has_track: bool, is_muted: bool, armed: bool) -> PublishStart {
    if !has_track {
        PublishStart::MissingTrack
    } else {
        match decide_open_input(is_muted, armed, /*input_stream_open=*/ false) {
            MicDecision::KeepClosed => PublishStart::KeepMicClosed,
            MicDecision::OpenInput => PublishStart::OpenInput,
        }
    }
}

/// Store `value` under `key`, handing the entry it displaces to
/// `on_displaced` (which is never called for an absent key).
fn replace_entry<T>(
    map: &mut HashMap<String, T>,
    key: &str,
    value: T,
    on_displaced: impl FnOnce(T),
) {
    if let Some(previous) = map.insert(key.to_string(), value) {
        on_displaced(previous);
    }
}

/// Lock-free single-producer / single-consumer FIFO of samples between the
/// decode task (producer) and the cpal output callback (consumer).
///
/// The callback runs on the audio thread, where it may not block, allocate
/// or take a lock — the previous `Mutex<VecDeque>` was contended with the
/// decode task, which held the lock across its own `drain`. Storage is
/// allocated once; [`push_slice`](Self::push_slice) and
/// [`drain_into`](Self::drain_into) only move two atomic indices.
///
/// Soundness of the `unsafe impl Sync` below rests on the SPSC contract:
///
/// * exactly one producer thread stores `tail` and writes slots; exactly one
///   consumer thread stores `head` and reads slots;
/// * the producer writes slot `tail & mask` only after observing (Acquire on
///   `head`) that the slot was consumed, and publishes `tail` (Release) only
///   after the data is written;
/// * the consumer reads slot `head & mask` only after observing (Acquire on
///   `tail`) that it was written, and publishes `head` (Release) only after
///   the data is read.
struct SpscSampleRing {
    slots: Box<[UnsafeCell<f32>]>,
    /// `capacity - 1`; the capacity is a power of two.
    mask: usize,
    /// Index of the oldest sample not yet read (consumer-owned).
    head: AtomicUsize,
    /// Index one past the newest written sample (producer-owned).
    tail: AtomicUsize,
}

unsafe impl Sync for SpscSampleRing {}

impl SpscSampleRing {
    /// A ring holding at least `min_samples` samples (rounded up to a power
    /// of two so the index wrap is a mask).
    fn with_capacity_samples(min_samples: usize) -> Self {
        let capacity = min_samples.max(2).next_power_of_two();
        let slots = (0..capacity)
            .map(|_| UnsafeCell::new(0.0))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            slots,
            mask: capacity - 1,
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
        }
    }

    fn capacity(&self) -> usize {
        self.mask + 1
    }

    /// Samples written but not yet read: exact for the consumer, a lower
    /// bound for the producer (it may not have seen the latest `head`).
    #[cfg(test)]
    fn len(&self) -> usize {
        self.tail
            .load(Ordering::Relaxed)
            .wrapping_sub(self.head.load(Ordering::Relaxed))
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[cfg(test)]
    fn is_full(&self) -> bool {
        self.len() >= self.capacity()
    }

    /// Producer: append `samples`, returning how many were accepted. Samples
    /// beyond the free space are dropped — never blocks, never allocates.
    fn push_slice(&self, samples: &[f32]) -> usize {
        let tail = self.tail.load(Ordering::Relaxed);
        // Pairs with the consumer's `head` Release store.
        let head = self.head.load(Ordering::Acquire);
        let free = self.capacity() - tail.wrapping_sub(head);
        let accepted = samples.len().min(free);
        for (i, &sample) in samples.iter().take(accepted).enumerate() {
            // SAFETY: Single producer exclusively owns slots `[tail, tail + accepted)`
            // after observing consumer's `head` with Acquire ordering; per-slot
            // `UnsafeCell<f32>` avoids aliasing whole-slice `&mut`/`&` references.
            unsafe {
                *self.slots[tail.wrapping_add(i) & self.mask].get() = sample;
            }
        }
        // Publishes the writes above to the consumer.
        self.tail
            .store(tail.wrapping_add(accepted), Ordering::Release);
        accepted
    }

    /// Consumer: discard the oldest samples until at most `max_buffered`
    /// remain, then fill `out` with what is left (zero-filling any
    /// shortfall). Returns how many samples of `out` came from the ring.
    ///
    /// The cap keeps playback from drifting behind live audio when the
    /// speaker's capture clock runs faster than this device's playback
    /// clock. Only the consumer may advance `head`, so the cap lives here
    /// rather than where the old buffer applied it (the producer's
    /// post-`extend` drain).
    fn drain_into(&self, out: &mut [f32], max_buffered: usize) -> usize {
        let mut head = self.head.load(Ordering::Relaxed);
        // Pairs with the producer's `tail` Release store.
        let tail = self.tail.load(Ordering::Acquire);
        let excess = tail.wrapping_sub(head).saturating_sub(max_buffered);
        if excess > 0 {
            head = head.wrapping_add(excess);
            // Frees the skipped slots for the producer.
            self.head.store(head, Ordering::Release);
        }
        let available = tail.wrapping_sub(head).min(out.len());
        for (i, slot) in out.iter_mut().enumerate() {
            *slot = if i < available {
                // SAFETY: Single consumer exclusively owns slots `[head, head + available)`
                // after observing producer's `tail` with Acquire ordering.
                unsafe { *self.slots[head.wrapping_add(i) & self.mask].get() }
            } else {
                0.0
            };
        }
        self.head
            .store(head.wrapping_add(available), Ordering::Release);
        available
    }
}

/// Current Unix epoch timestamp in milliseconds for decoded frame tracking.
fn now_unix_ms() -> f64 {
    universal_time::SystemTime::now()
        .duration_since(universal_time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

/// Check if a MoQ broadcast path looks like a 64-char hex Nostr pubkey.
fn is_hex_pubkey(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Smooth soft-limiter keeping multi-speaker sums inside `[-1.0, 1.0]` without
/// harsh digital clipping. Linear for `|x| <= 0.85`, smooth knee above.
fn soft_clip(x: f32) -> f32 {
    let ax = x.abs();
    if ax <= 0.85 {
        x
    } else {
        let excess = ax - 0.85;
        let limited = 0.85 + 0.15 * (excess / (0.15 + excess));
        limited.copysign(x).clamp(-1.0, 1.0)
    }
}

/// Interleaved multi-channel PCM -> mono downmix into `out` (appends).
fn downmix_to_mono(samples: &[f32], channels: usize, out: &mut Vec<f32>) {
    if channels <= 1 {
        out.extend_from_slice(samples);
        return;
    }
    let inv = 1.0 / (channels as f32);
    for frame in samples.chunks_exact(channels) {
        let sum: f32 = frame.iter().copied().sum();
        out.push(sum * inv);
    }
}

/// Lightweight stateful linear resampler between hardware PCM rate (e.g. 44.1 kHz)
/// and Opus's canonical 48 kHz rate. Zero external dependencies, zero allocation
/// in steady state when writing into a preallocated buffer.
#[derive(Debug, Clone)]
struct LinearResampler {
    in_rate: u32,
    out_rate: u32,
    /// Fractional position inside the current input buffer relative to the
    /// previous tail sample (`prev_sample`), always `>= 0.0`.
    frac: f64,
    prev_sample: f32,
    has_prev: bool,
    /// Preallocated circular tail buffer retaining excess resampled output
    /// samples produced past `out_frames` (e.g. on upsampling ratios such as
    /// 48 kHz -> 96 kHz or odd callback sizes) so RT audio callbacks emit exact
    /// frame counts with zero sample drops and zero heap allocations.
    tail_buf: Vec<f32>,
    tail_head: usize,
    tail_len: usize,
}

impl LinearResampler {
    fn new(in_rate: u32, out_rate: u32) -> Self {
        let in_rate = in_rate.max(1);
        let out_rate = out_rate.max(1);
        let tail_cap = if in_rate == out_rate {
            0
        } else {
            ((out_rate / in_rate) as usize).saturating_add(16).max(64)
        };
        Self {
            in_rate,
            out_rate,
            frac: 0.0,
            prev_sample: 0.0,
            has_prev: false,
            tail_buf: vec![0.0; tail_cap],
            tail_head: 0,
            tail_len: 0,
        }
    }

    fn is_identity(&self) -> bool {
        self.in_rate == self.out_rate
    }

    #[inline]
    fn tail_push(&mut self, sample: f32) {
        let cap = self.tail_buf.len();
        if cap == 0 {
            return;
        }
        if self.tail_len < cap {
            let write_idx = (self.tail_head + self.tail_len) % cap;
            self.tail_buf[write_idx] = sample;
            self.tail_len += 1;
        } else {
            self.tail_buf[self.tail_head] = sample;
            self.tail_head = (self.tail_head + 1) % cap;
        }
    }

    #[inline]
    fn tail_pop(&mut self) -> Option<f32> {
        if self.tail_len == 0 {
            return None;
        }
        let sample = self.tail_buf[self.tail_head];
        self.tail_head = (self.tail_head + 1) % self.tail_buf.len();
        self.tail_len -= 1;
        Some(sample)
    }

    /// Resample `input` (mono at `in_rate`) and append all resulting samples at
    /// `out_rate` into `out` (used by capture/encode pipelines).
    fn process_into(&mut self, input: &[f32], out: &mut Vec<f32>) {
        while let Some(sample) = self.tail_pop() {
            out.push(sample);
        }
        if input.is_empty() {
            return;
        }
        if self.is_identity() {
            out.extend_from_slice(input);
            self.prev_sample = *input.last().unwrap_or(&0.0);
            self.has_prev = true;
            return;
        }
        let step = (self.in_rate as f64) / (self.out_rate as f64);
        let len = input.len();
        let len_f = len as f64;
        let prev = if self.has_prev {
            self.prev_sample
        } else {
            input[0]
        };

        // Keep `pos` in `[0.0, len as f64)` where index 0 interpolates the
        // `prev -> input[0]` transition on continuation.
        let mut k: usize = 0;
        loop {
            let pos = self.frac + step * (k as f64);
            if pos >= len_f {
                self.frac = pos - len_f;
                break;
            }
            let idx = pos.floor() as usize;
            let t = (pos - (idx as f64)) as f32;
            let s0 = if idx == 0 { prev } else { input[idx - 1] };
            let s1 = input[idx];
            out.push(s0 + (s1 - s0) * t);
            k += 1;
        }
        self.prev_sample = input[len - 1];
        self.has_prev = true;
    }

    /// Compute the exact number of input frames at `in_rate` required to produce
    /// `out_frames` output frames at `out_rate`, accounting for any carryover
    /// samples already buffered in `tail_buf`.
    fn input_frames_for(&self, out_frames: usize) -> usize {
        if out_frames == 0 {
            return 0;
        }
        if self.is_identity() {
            return out_frames;
        }
        let rem = out_frames.saturating_sub(self.tail_len);
        if rem == 0 {
            return 0;
        }
        let step = (self.in_rate as f64) / (self.out_rate as f64);
        let last_pos = self.frac + step * ((rem - 1) as f64);
        (last_pos.floor() as usize) + 1
    }

    /// Produce up to `out_frames` resampled output samples into `out` without
    /// dropping excess samples across callbacks or allocating in RT callbacks
    /// (provided `out` has capacity `>= out_frames`).
    fn process_exact_into(&mut self, input: &[f32], out_frames: usize, out: &mut Vec<f32>) {
        if out_frames == 0 {
            return;
        }
        if self.is_identity() {
            let take = out_frames.min(input.len());
            out.extend_from_slice(&input[..take]);
            if let Some(&last) = input[..take].last() {
                self.prev_sample = last;
                self.has_prev = true;
            }
            return;
        }

        let target_len = out.len() + out_frames;
        while out.len() < target_len {
            let Some(sample) = self.tail_pop() else {
                break;
            };
            out.push(sample);
        }

        if input.is_empty() {
            return;
        }

        let step = (self.in_rate as f64) / (self.out_rate as f64);
        let len = input.len();
        let len_f = len as f64;
        let prev = if self.has_prev {
            self.prev_sample
        } else {
            input[0]
        };

        let mut k: usize = 0;
        loop {
            let pos = self.frac + step * (k as f64);
            if pos >= len_f {
                self.frac = pos - len_f;
                break;
            }
            let idx = pos.floor() as usize;
            let t = (pos - (idx as f64)) as f32;
            let s0 = if idx == 0 { prev } else { input[idx - 1] };
            let s1 = input[idx];
            let sample = s0 + (s1 - s0) * t;
            if out.len() < target_len {
                out.push(sample);
            } else {
                self.tail_push(sample);
            }
            k += 1;
        }
        self.prev_sample = input[len - 1];
        self.has_prev = true;
    }
}

/// One remote speaker channel in the shared desktop output mixer.
struct MixerChannel {
    pubkey: String,
    ring: Arc<SpscSampleRing>,
    gain: Arc<AtomicU32>,
}

/// Mix all active `MixerChannel`s into a mono 48 kHz `mix_buf`, applying per-speaker
/// gain, `master_volume`, `is_deafened`, and [`soft_clip`]. Pure and RT-safe
/// (no allocations if `mix_buf` and `tmp_buf` are preallocated).
fn mix_channels_48k(
    channels: &[MixerChannel],
    frames_48k: usize,
    master_volume: f32,
    is_deafened: bool,
    mix_buf: &mut [f32],
    tmp_buf: &mut [f32],
) {
    let n = frames_48k.min(mix_buf.len()).min(tmp_buf.len());
    mix_buf[..n].fill(0.0);
    if channels.is_empty() {
        return;
    }
    let effective_master = if is_deafened || !master_volume.is_finite() {
        0.0
    } else {
        master_volume.clamp(0.0, 1.5)
    };
    for ch in channels {
        let got = ch.ring.drain_into(&mut tmp_buf[..n], RING_BUFFER_MAX_SAMPLES);
        if got == 0 || effective_master <= 0.0001 {
            continue;
        }
        let raw_gain = f32::from_bits(ch.gain.load(Ordering::Relaxed));
        let gain = if raw_gain.is_finite() {
            raw_gain.clamp(0.0, 2.0) * effective_master
        } else {
            effective_master
        };
        if gain <= 0.0001 {
            continue;
        }
        for i in 0..got {
            mix_buf[i] += tmp_buf[i] * gain;
        }
    }
    if effective_master > 0.0001 {
        for sample in &mut mix_buf[..n] {
            *sample = soft_clip(*sample);
        }
    }
}

/// Select the best F32 input config supported by `device`: prefer 48 kHz mono,
/// then 48 kHz lowest channel count, then device default F32 config.
fn select_input_config(device: &cpal::Device) -> Result<cpal::StreamConfig, String> {
    use cpal::traits::DeviceTrait;
    if let Ok(configs) = device.supported_input_configs() {
        let mut best: Option<(u8, u16, cpal::StreamConfig)> = None;
        for range in configs {
            if range.sample_format() != cpal::SampleFormat::F32 {
                continue;
            }
            let min_sr = range.min_sample_rate().0;
            let max_sr = range.max_sample_rate().0;
            let (tier, rate) = if min_sr <= SAMPLE_RATE && SAMPLE_RATE <= max_sr {
                (0u8, SAMPLE_RATE)
            } else {
                let nearest = if SAMPLE_RATE < min_sr { min_sr } else { max_sr };
                (1u8, nearest)
            };
            let channels = range.channels();
            let candidate = range.with_sample_rate(cpal::SampleRate(rate)).config();
            let better = match &best {
                None => true,
                Some((best_tier, best_ch, _)) => (tier, channels) < (*best_tier, *best_ch),
            };
            if better {
                best = Some((tier, channels, candidate));
            }
        }
        if let Some((_, _, cfg)) = best {
            return Ok(cfg);
        }
    }
    device
        .default_input_config()
        .map(|c| c.config())
        .map_err(|e| format!("No supported input config: {e}"))
}

/// Select the best F32 output config supported by `device`: prefer 48 kHz stereo/mono,
/// else device default F32 config.
fn select_output_config(device: &cpal::Device) -> Result<cpal::StreamConfig, String> {
    use cpal::traits::DeviceTrait;
    if let Ok(configs) = device.supported_output_configs() {
        let mut best: Option<(u8, u16, cpal::StreamConfig)> = None;
        for range in configs {
            if range.sample_format() != cpal::SampleFormat::F32 {
                continue;
            }
            let min_sr = range.min_sample_rate().0;
            let max_sr = range.max_sample_rate().0;
            let (tier, rate) = if min_sr <= SAMPLE_RATE && SAMPLE_RATE <= max_sr {
                (0u8, SAMPLE_RATE)
            } else {
                let nearest = if SAMPLE_RATE < min_sr { min_sr } else { max_sr };
                (1u8, nearest)
            };
            let channels = range.channels();
            let candidate = range.with_sample_rate(cpal::SampleRate(rate)).config();
            let better = match &best {
                None => true,
                Some((best_tier, best_ch, _)) => (tier, channels) < (*best_tier, *best_ch),
            };
            if better {
                best = Some((tier, channels, candidate));
            }
        }
        if let Some((_, _, cfg)) = best {
            return Ok(cfg);
        }
    }
    device
        .default_output_config()
        .map(|c| c.config())
        .map_err(|e| format!("No supported output config: {e}"))
}

/// Enumerate available microphone input devices on desktop via `cpal`.
pub fn list_input_devices() -> Vec<AudioDeviceInfo> {
    use cpal::traits::{DeviceTrait, HostTrait};
    let host = cpal::default_host();
    let Ok(devices) = host.input_devices() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (idx, dev) in devices.enumerate() {
        let name = dev
            .name()
            .ok()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| format!("Microphone {}", idx + 1));
        if seen.insert(name.clone()) {
            out.push(AudioDeviceInfo {
                device_id: name.clone(),
                label: name,
            });
        }
    }
    out
}

enum NativeCmd {
    Connect {
        relay_url: String,
        namespace: String,
        jwt: String,
        my_pubkey: String,
        reply: oneshot::Sender<Result<(), String>>,
    },
    StartPublishing {
        reply: oneshot::Sender<Result<(), String>>,
    },
    SetMuted {
        muted: bool,
        reply: oneshot::Sender<Result<(), String>>,
    },
    SetInputDevice {
        device_id: Option<String>,
        reply: oneshot::Sender<Result<(), String>>,
    },
    SubscribeToParticipant {
        pubkey: String,
        reply: oneshot::Sender<Result<(), String>>,
    },
    UnsubscribeFromParticipant {
        pubkey: String,
        reply: oneshot::Sender<Result<(), String>>,
    },
    Disconnect {
        reply: oneshot::Sender<Result<(), String>>,
    },
}

struct SharedState {
    last_mic_level: Arc<AtomicU32>,
    participant_levels: Arc<StdMutex<HashMap<String, f32>>>,
    participant_volumes: Arc<StdMutex<HashMap<String, Arc<AtomicU32>>>>,
    master_volume: Arc<AtomicU32>,
    is_deafened: Arc<AtomicBool>,
    announced_participants: Arc<StdMutex<HashSet<String>>>,
    last_frame_ms: Arc<StdMutex<HashMap<String, f64>>>,
    jwt_refresh_due: Arc<AtomicBool>,
    reconnect_requested: Arc<AtomicBool>,
}

#[derive(Clone)]
pub struct NativeBridge {
    cmd_tx: mpsc::UnboundedSender<NativeCmd>,
    shared: Arc<StdMutex<SharedState>>,
}

impl NativeBridge {
    pub fn new() -> Self {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let mic_level = Arc::new(AtomicU32::new(0.0f32.to_bits()));
        let participant_levels = Arc::new(StdMutex::new(HashMap::new()));
        let participant_volumes = Arc::new(StdMutex::new(HashMap::new()));
        let master_volume = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let is_deafened = Arc::new(AtomicBool::new(false));
        let announced_participants = Arc::new(StdMutex::new(HashSet::new()));
        let last_frame_ms = Arc::new(StdMutex::new(HashMap::new()));
        let jwt_refresh_due = Arc::new(AtomicBool::new(false));
        let reconnect_requested = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(StdMutex::new(SharedState {
            last_mic_level: mic_level.clone(),
            participant_levels: participant_levels.clone(),
            participant_volumes: participant_volumes.clone(),
            master_volume: master_volume.clone(),
            is_deafened: is_deafened.clone(),
            announced_participants: announced_participants.clone(),
            last_frame_ms: last_frame_ms.clone(),
            jwt_refresh_due: jwt_refresh_due.clone(),
            reconnect_requested: reconnect_requested.clone(),
        }));
        let is_muted = Arc::new(AtomicBool::new(true));
        let is_muted_clone = is_muted.clone();
        let encoding_shutdown = Arc::new(AtomicBool::new(false));
        let encoding_shutdown_clone = encoding_shutdown.clone();
        let mic_level_clone = mic_level.clone();
        let participant_levels_clone = participant_levels.clone();
        let participant_volumes_clone = participant_volumes.clone();
        let master_volume_clone = master_volume.clone();
        let is_deafened_clone = is_deafened.clone();
        let announced_clone = announced_participants.clone();
        let last_frame_ms_clone = last_frame_ms.clone();
        let jwt_refresh_due_clone = jwt_refresh_due.clone();
        let reconnect_requested_clone = reconnect_requested.clone();
        std::thread::spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    log::error!("Failed to create audio runtime: {}", e);
                    return;
                }
            };
            rt.block_on(async move {
                let (sub_complete_tx, sub_complete_rx) = mpsc::unbounded_channel();
                let mut engine = Engine {
                    cmd_rx,
                    sub_complete_tx,
                    sub_complete_rx,
                    session_gen: 0,
                    next_subscribe_id: 0,
                    quic_endpoint: None,
                    moq_session: None,
                    pub_origin: None,
                    sub_origin: None,
                    local_pubkey: None,
                    broadcast: None,
                    catalog_track: None,
                    track: None,
                    capture_effects: CaptureAcousticEffects::default(),
                    input_stream: None,
                    selected_input_device: None,
                    output_stream: None,
                    mixer_channels: Arc::new(StdMutex::new(Vec::new())),
                    announce_task: None,
                    pending_subscribes: HashMap::new(),
                    subscribers: HashMap::new(),
                    is_muted: is_muted_clone,
                    encoding_shutdown: encoding_shutdown_clone,
                    mic_level: mic_level_clone,
                    participant_levels: participant_levels_clone,
                    participant_volumes: participant_volumes_clone,
                    master_volume: master_volume_clone,
                    is_deafened: is_deafened_clone,
                    announced_participants: announced_clone,
                    last_frame_ms: last_frame_ms_clone,
                    jwt_refresh_tracker: JwtRefreshTracker::default(),
                    cliff_detector: AudioCliffDetector::default(),
                    jwt_refresh_due: jwt_refresh_due_clone,
                    reconnect_requested: reconnect_requested_clone,
                    publishing_armed: false,
                };
                engine.run().await;
            });
        });
        NativeBridge { cmd_tx, shared }
    }

    pub async fn connect(
        &self,
        relay_url: &str,
        namespace: &str,
        jwt: &str,
        my_pubkey: &str,
    ) -> Result<(), String> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(NativeCmd::Connect {
                relay_url: relay_url.to_string(),
                namespace: namespace.to_string(),
                jwt: jwt.to_string(),
                my_pubkey: my_pubkey.to_string(),
                reply: tx,
            })
            .map_err(|e| e.to_string())?;
        rx.await.map_err(|e| e.to_string())??;
        Ok(())
    }

    pub async fn start_publishing(&self) -> Result<(), String> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(NativeCmd::StartPublishing { reply: tx })
            .map_err(|e| e.to_string())?;
        rx.await.map_err(|e| e.to_string())?
    }

    pub async fn set_muted(&self, muted: bool) -> Result<(), String> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(NativeCmd::SetMuted { muted, reply: tx })
            .map_err(|e| e.to_string())?;
        rx.await.map_err(|e| e.to_string())?
    }

    pub async fn subscribe(&self, pubkey: &str) -> Result<(), String> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(NativeCmd::SubscribeToParticipant {
                pubkey: pubkey.to_string(),
                reply: tx,
            })
            .map_err(|e| e.to_string())?;
        rx.await.map_err(|e| e.to_string())??;
        Ok(())
    }

    pub async fn unsubscribe(&self, pubkey: &str) -> Result<(), String> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(NativeCmd::UnsubscribeFromParticipant {
                pubkey: pubkey.to_string(),
                reply: tx,
            })
            .map_err(|e| e.to_string())?;
        rx.await.map_err(|e| e.to_string())??;
        Ok(())
    }

    pub async fn disconnect(&self) -> Result<(), String> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(NativeCmd::Disconnect { reply: tx })
            .map_err(|e| e.to_string())?;
        rx.await.map_err(|e| e.to_string())??;
        Ok(())
    }

    /// Read the most recent mic level (0.0–1.0). Phase 1.5 energy-gated
    /// speaking detection polls this every 100ms.
    pub fn get_mic_level(&self) -> f32 {
        f32::from_bits(
            self.shared
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .last_mic_level
                .load(Ordering::Relaxed),
        )
    }

    /// Phase 3.7: Read all per-participant peak levels as a `{pubkey: level}`
    /// map. Remote speaking detection polls this every 100ms.
    pub fn get_all_participant_levels(&self) -> HashMap<String, f32> {
        let shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let levels = shared.participant_levels.lock().unwrap_or_else(|e| e.into_inner());
        levels.clone()
    }

    /// Set playback gain (0.0–2.0) for a single remote speaker.
    pub fn set_participant_volume(&self, pubkey: &str, volume: f32) {
        let clamped = if volume.is_finite() {
            volume.clamp(0.0, 2.0)
        } else {
            1.0
        };
        let shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let mut volumes = shared
            .participant_volumes
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        volumes
            .entry(pubkey.to_string())
            .and_modify(|atom| atom.store(clamped.to_bits(), Ordering::Relaxed))
            .or_insert_with(|| Arc::new(AtomicU32::new(clamped.to_bits())));
    }

    /// Set master output volume (0.0–1.5) for all remote speakers.
    pub fn set_master_volume(&self, volume: f32) {
        let clamped = if volume.is_finite() {
            volume.clamp(0.0, 1.5)
        } else {
            1.0
        };
        let shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        shared
            .master_volume
            .store(clamped.to_bits(), Ordering::Relaxed);
    }

    /// Mute/unmute all incoming remote audio locally (deafen).
    pub fn set_deafened(&self, deafened: bool) {
        let shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        shared.is_deafened.store(deafened, Ordering::Relaxed);
    }

    /// Switch the microphone input device (`None` = system default).
    pub async fn set_input_device(&self, device_id: Option<&str>) -> Result<(), String> {
        let (tx, rx) = oneshot::channel();
        self.cmd_tx
            .send(NativeCmd::SetInputDevice {
                device_id: device_id.map(str::to_string),
                reply: tx,
            })
            .map_err(|e| e.to_string())?;
        rx.await.map_err(|e| e.to_string())?
    }

    /// Return remote speaker pubkeys currently announced on the MoQ relay.
    pub fn poll_announced_participants(&self) -> Vec<String> {
        let shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let announced = shared
            .announced_participants
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        announced.iter().cloned().collect()
    }

    /// Return all remote speakers' last decoded frame timestamps (Unix ms).
    pub fn get_all_last_frame_ms(&self) -> HashMap<String, f64> {
        let shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let map = shared
            .last_frame_ms
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.clone()
    }

    /// Consume and return whether the proactive 540s MoQ JWT refresh/recycle
    /// deadline has elapsed since connect.
    pub fn take_jwt_refresh_due(&self) -> bool {
        let shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        shared.jwt_refresh_due.swap(false, Ordering::AcqRel)
    }

    /// Consume and return whether the audio-cliff detector (>3s stalled decoded
    /// frames while connected) or a network handover requested a reconnect.
    pub fn take_reconnect_requested(&self) -> bool {
        let shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        shared.reconnect_requested.swap(false, Ordering::AcqRel)
    }

    /// Signal an immediate session reconnect (e.g. from Android Wi-Fi↔cellular
    /// network handover).
    pub fn request_handover_reconnect(&self) {
        let shared = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        shared.reconnect_requested.store(true, Ordering::Release);
    }
}

impl Default for NativeBridge {
    fn default() -> Self {
        Self::new()
    }
}

/// Completion payload sent back to [`Engine`] from a background per-speaker
/// MoQ ANNOUNCE wait task so waiting for unannounced speakers never stalls the
/// main audio command loop.
struct PendingSubscribeComplete {
    session_gen: u64,
    subscribe_id: u64,
    pubkey: String,
    result: Result<moq_lite::TrackConsumer, String>,
    reply: oneshot::Sender<Result<(), String>>,
}

struct Engine {
    cmd_rx: mpsc::UnboundedReceiver<NativeCmd>,
    sub_complete_tx: mpsc::UnboundedSender<PendingSubscribeComplete>,
    sub_complete_rx: mpsc::UnboundedReceiver<PendingSubscribeComplete>,
    /// Monotonic session epoch bumped on disconnect to discard stale async waits.
    session_gen: u64,
    /// Monotonic per-subscribe wait token so unsubscribe/re-subscribe cancels races.
    next_subscribe_id: u64,
    quic_endpoint: Option<web_transport_quinn::quinn::Endpoint>,
    moq_session: Option<moq_lite::Session>,
    /// Dedicated publish origin (outgoing local speaker broadcasts only).
    pub_origin: Option<moq_lite::OriginProducer>,
    /// Dedicated subscribe origin (incoming remote speaker broadcasts only).
    sub_origin: Option<moq_lite::OriginProducer>,
    local_pubkey: Option<String>,
    broadcast: Option<moq_lite::BroadcastProducer>,
    #[allow(dead_code)]
    catalog_track: Option<moq_lite::TrackProducer>,
    track: Option<moq_lite::TrackProducer>,
    /// Acoustic effects (`AEC`/`NS`/`AGC`) declared BEFORE `input_stream` so
    /// even an implicit drop releases effects strictly prior to `AudioRecord`.
    capture_effects: CaptureAcousticEffects,
    input_stream: Option<cpal::Stream>,
    selected_input_device: Option<String>,
    /// Single shared cpal output stream mixing all active remote speakers.
    output_stream: Option<cpal::Stream>,
    mixer_channels: Arc<StdMutex<Vec<MixerChannel>>>,
    announce_task: Option<tokio::task::AbortHandle>,
    /// In-flight async ANNOUNCE wait tasks keyed by speaker pubkey.
    pending_subscribes: HashMap<String, (u64, tokio::task::AbortHandle)>,
    subscribers: HashMap<String, SubState>,
    is_muted: Arc<AtomicBool>,
    encoding_shutdown: Arc<AtomicBool>,
    publishing_armed: bool,
    mic_level: Arc<AtomicU32>,
    participant_levels: Arc<StdMutex<HashMap<String, f32>>>,
    participant_volumes: Arc<StdMutex<HashMap<String, Arc<AtomicU32>>>>,
    master_volume: Arc<AtomicU32>,
    is_deafened: Arc<AtomicBool>,
    announced_participants: Arc<StdMutex<HashSet<String>>>,
    last_frame_ms: Arc<StdMutex<HashMap<String, f64>>>,
    jwt_refresh_tracker: JwtRefreshTracker,
    cliff_detector: AudioCliffDetector,
    jwt_refresh_due: Arc<AtomicBool>,
    reconnect_requested: Arc<AtomicBool>,
}

struct SubState {
    _decode_task: tokio::task::AbortHandle,
}

impl SubState {
    fn abort(self) {
        self._decode_task.abort();
    }
}

/// Track `new` as the subscription for `pubkey`, aborting the one it
/// replaces. A re-subscribe used to overwrite the entry alone, which left
/// the previous decode task (and its output stream) running until the
/// remote track ended.
fn replace_subscriber(subscribers: &mut HashMap<String, SubState>, pubkey: &str, new: SubState) {
    replace_entry(subscribers, pubkey, new, SubState::abort);
}

impl Engine {
    fn close_input_stream(&mut self) {
        self.encoding_shutdown.store(true, Ordering::Relaxed);
        // Always release acoustic effects (AEC/NS/AGC) strictly BEFORE dropping
        // the capture stream / AudioRecord.
        let _ = self.capture_effects.release_before_capture_drop();
        self.input_stream = None;
    }

    fn poll_health_timers(&mut self) {
        let is_connected = self.moq_session.is_some();
        if !is_connected {
            return;
        }
        let now_ms = now_unix_ms();
        if self.jwt_refresh_tracker.poll_refresh_due(now_ms) {
            log::info!(
                "Nests: proactive {}s MoQ JWT refresh/recycle due ({}s TTL)",
                MOQ_JWT_PROACTIVE_REFRESH_SECS,
                MOQ_JWT_TTL_SECS
            );
            self.jwt_refresh_due.store(true, Ordering::Release);
            self.reconnect_requested.store(true, Ordering::Release);
        }
        if !self.subscribers.is_empty() {
            let subscribed: HashSet<String> = self.subscribers.keys().cloned().collect();
            let snapshot = self
                .last_frame_ms
                .lock()
                .map(|m| m.clone())
                .unwrap_or_default();
            if self
                .cliff_detector
                .poll_stalled(is_connected, &subscribed, &snapshot, now_ms)
            {
                log::warn!(
                    "Nests: audio cliff detected (> {} ms consecutive stalled decoded frames); requesting reconnect",
                    AUDIO_CLIFF_STALL_MS
                );
                self.reconnect_requested.store(true, Ordering::Release);
            }
        }
    }

    async fn run(&mut self) {
        let mut health_tick = tokio::time::interval(std::time::Duration::from_secs(1));
        health_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                cmd = self.cmd_rx.recv() => {
                    match cmd {
                        Some(cmd) => self.handle_cmd(cmd).await,
                        None => break,
                    }
                }
                Some(done) = self.sub_complete_rx.recv() => {
                    self.finish_pending_subscribe(done);
                }
                _ = health_tick.tick() => {
                    self.poll_health_timers();
                }
            }
        }
        self.do_disconnect();
    }

    async fn handle_cmd(&mut self, cmd: NativeCmd) {
        match cmd {
            NativeCmd::Connect {
                relay_url,
                namespace,
                jwt,
                my_pubkey,
                reply,
            } => {
                let _ = reply.send(self.do_connect(&relay_url, &namespace, &jwt, &my_pubkey).await);
            }
            NativeCmd::StartPublishing { reply } => {
                self.publishing_armed = true;
                let _ = reply.send(self.do_start_publishing());
            }
            NativeCmd::SetMuted { muted, reply } => {
                self.is_muted.store(muted, Ordering::Relaxed);
                // Unmuting an armed publisher that started muted opens the
                // input stream here; everything else leaves the device alone.
                let result =
                    match decide_open_input(muted, self.publishing_armed, self.input_stream.is_some())
                    {
                        MicDecision::OpenInput => match self.open_input_stream() {
                            Ok(()) => Ok(()),
                            Err(e) => {
                                // The microphone could not be opened: stay
                                // muted so the flag never claims an open
                                // microphone that does not exist.
                                self.is_muted.store(true, Ordering::Relaxed);
                                Err(e)
                            }
                        },
                        MicDecision::KeepClosed => Ok(()),
                    };
                let _ = reply.send(result);
            }
            NativeCmd::SetInputDevice { device_id, reply } => {
                self.selected_input_device = device_id.filter(|s| !s.trim().is_empty());
                let result = if self.input_stream.is_some() {
                    // Restart capture stream on the newly chosen device cleanly.
                    // Release acoustic effects before dropping the capture stream.
                    self.close_input_stream();
                    if !self.is_muted.load(Ordering::Relaxed) && self.publishing_armed {
                        self.open_input_stream()
                    } else {
                        Ok(())
                    }
                } else {
                    Ok(())
                };
                let _ = reply.send(result);
            }
            NativeCmd::SubscribeToParticipant { pubkey, reply } => {
                self.start_subscribe(pubkey, reply);
            }
            NativeCmd::UnsubscribeFromParticipant { pubkey, reply } => {
                if let Some((_, handle)) = self.pending_subscribes.remove(&pubkey) {
                    handle.abort();
                }
                if let Some(sub) = self.subscribers.remove(&pubkey) {
                    sub._decode_task.abort();
                }
                if let Ok(mut channels) = self.mixer_channels.lock() {
                    channels.retain(|c| c.pubkey != pubkey);
                }
                if let Ok(mut map) = self.participant_levels.lock() {
                    map.remove(&pubkey);
                }
                if let Ok(mut map) = self.last_frame_ms.lock() {
                    map.remove(&pubkey);
                }
                if self.subscribers.is_empty() {
                    self.output_stream = None;
                }
                let _ = reply.send(Ok(()));
            }
            NativeCmd::Disconnect { reply } => {
                self.do_disconnect();
                let _ = reply.send(Ok(()));
            }
        }
    }

    async fn do_connect(
        &mut self,
        relay_url: &str,
        namespace: &str,
        jwt: &str,
        my_pubkey: &str,
    ) -> Result<(), String> {
        // Tear down any previous session, capture/output streams, subscribers,
        // and mixer channels before establishing a fresh connection.
        self.do_disconnect();

        let mut url = validate_public_https_url(relay_url)?;

        // The MoQ convention puts the namespace in the
        // URL path: `https://moq.nostrnests.com:4443/nests/30312:<pk>:<d>?jwt=...`
        // The moq-rs relay uses the path to scope the session's announce root.
        if !namespace.is_empty() {
            let path = format!("/{}", namespace);
            url.set_path(&path);
        }

        if !jwt.is_empty() {
            url.query_pairs_mut().append_pair("jwt", jwt);
        }

        let (quic_endpoint, wt_session) = dial_pinned_webtransport(url).await?;

        // Separate publish and subscribe origins so local broadcasts never echo
        // back into remote discovery and passive listeners never announce a
        // phantom local broadcast.
        let pub_origin = moq_lite::Origin::random().produce();
        let sub_origin = moq_lite::Origin::random().produce();

        let client = moq_lite::Client::new()
            .with_publish(pub_origin.consume())
            .with_consume(sub_origin.clone());
        let session = match client.connect(wt_session).await {
            Ok(session) => session,
            Err(e) => {
                quic_endpoint.close(0u32.into(), b"moq_connect_failed");
                return Err(format!("MoQ connect failed: {}", e));
            }
        };

        // Spawn MoQ ANNOUNCE discovery task watching remote speaker broadcasts
        // strictly on the subscribe origin.
        if let Some(old_announce) = self.announce_task.take() {
            old_announce.abort();
        }
        if let Ok(mut set) = self.announced_participants.lock() {
            set.clear();
        }
        let mut announce_consumer = sub_origin.consume();
        let announced_set = self.announced_participants.clone();
        let my_pk_owned = my_pubkey.to_string();
        let announce_handle = tokio::spawn(async move {
            while let Some((path, broadcast_opt)) = announce_consumer.announced().await {
                let path_str = path.as_str().trim_start_matches('/');
                if !is_hex_pubkey(path_str) || path_str.eq_ignore_ascii_case(&my_pk_owned) {
                    continue;
                }
                if let Ok(mut set) = announced_set.lock() {
                    if broadcast_opt.is_some() {
                        set.insert(path_str.to_string());
                    } else {
                        set.remove(path_str);
                    }
                }
            }
        });
        self.announce_task = Some(announce_handle.abort_handle());

        self.quic_endpoint = Some(quic_endpoint);
        self.moq_session = Some(session);
        self.pub_origin = Some(pub_origin);
        self.sub_origin = Some(sub_origin);
        self.local_pubkey = Some(my_pubkey.to_string());
        self.jwt_refresh_tracker.on_connected(now_unix_ms());
        self.cliff_detector.reset();
        self.jwt_refresh_due.store(false, Ordering::Release);
        self.reconnect_requested.store(false, Ordering::Release);

        Ok(())
    }

    /// Lazily create and announce the local speaker broadcast (`audio/data` +
    /// `catalog.json`) strictly when publishing starts — never for listeners.
    fn ensure_local_broadcast(&mut self) -> Result<(), String> {
        if self.track.is_some() {
            return Ok(());
        }
        let pub_origin = self
            .pub_origin
            .as_ref()
            .ok_or_else(|| NO_TRACK_ERROR.to_string())?
            .clone();
        let my_pubkey = self
            .local_pubkey
            .as_deref()
            .filter(|pk| !pk.is_empty())
            .ok_or_else(|| NO_TRACK_ERROR.to_string())?
            .to_string();

        let mut broadcast_producer = moq_lite::Broadcast::new().produce();
        // Track name is the literal `"audio/data"` — wire-compatible with
        // `public/moq-nest.js` and external MoQ watchers.
        let track = broadcast_producer
            .create_track(moq_lite::Track::new("audio/data"))
            .map_err(|e| format!("Create audio track failed: {}", e))?;

        // Publish informative `"catalog.json"` matching `public/moq-nest.js`
        // so external MoQ watchers can discover and configure Opus decoding.
        let mut catalog_track = broadcast_producer
            .create_track(moq_lite::Track::new("catalog.json"))
            .map_err(|e| format!("Create catalog track failed: {}", e))?;
        let mut catalog_group = catalog_track
            .append_group()
            .map_err(|e| format!("Create catalog group failed: {}", e))?;
        catalog_group
            .write_frame(build_catalog_json_bytes())
            .map_err(|e| format!("Write catalog frame failed: {}", e))?;
        let _ = catalog_group.finish();

        // Broadcast path is the local user's hex pubkey — other clients
        // subscribe via `consume({pubkey})` then `subscribe_track("audio/data")`.
        pub_origin.publish_broadcast(my_pubkey.as_str(), broadcast_producer.consume());
        self.broadcast = Some(broadcast_producer);
        self.catalog_track = Some(catalog_track);
        self.track = Some(track);
        Ok(())
    }

    fn teardown_local_broadcast(&mut self) {
        self.track = None;
        self.catalog_track = None;
        self.broadcast = None;
    }

    fn do_start_publishing(&mut self) -> Result<(), String> {
        let can_publish = self.pub_origin.is_some()
            && self
                .local_pubkey
                .as_deref()
                .is_some_and(|pk| !pk.is_empty());
        match decide_publish_start(
            can_publish,
            self.is_muted.load(Ordering::Relaxed),
            self.publishing_armed,
        ) {
            // Decided before the device is touched: without a connected publish
            // origin there is nothing to publish into, and the microphone must not open.
            PublishStart::MissingTrack => {
                self.publishing_armed = false;
                Err(NO_TRACK_ERROR.to_string())
            }
            // A (re)start always builds a fresh stream, so an existing one
            // does not count as open here. While muted the microphone stays
            // closed: the first unmute (`SetMuted`) opens it.
            PublishStart::KeepMicClosed => {
                if let Err(e) = self.ensure_local_broadcast() {
                    self.teardown_local_broadcast();
                    self.publishing_armed = false;
                    return Err(e);
                }
                log::info!("Nests: publishing armed muted; the microphone stays closed until unmute");
                Ok(())
            }
            PublishStart::OpenInput => {
                if let Err(e) = self.ensure_local_broadcast() {
                    self.teardown_local_broadcast();
                    self.publishing_armed = false;
                    return Err(e);
                }
                if let Err(e) = self.open_input_stream() {
                    self.teardown_local_broadcast();
                    self.publishing_armed = false;
                    return Err(e);
                }
                Ok(())
            }
        }
    }

    /// Open the capture device and spawn the encoding thread. Only reached
    /// through [`decide_open_input`] — never while muted.
    fn open_input_stream(&mut self) -> Result<(), String> {
        let result = self.open_input_stream_inner();
        if result.is_err() {
            // Never leave a capture stream or acoustic effects attached without an encoding thread.
            self.close_input_stream();
        }
        result
    }

    fn open_input_stream_inner(&mut self) -> Result<(), String> {
        use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

        let track = self
            .track
            .clone()
            .ok_or_else(|| NO_TRACK_ERROR.to_string())?;

        // Signal any prior encoder thread to stop via its own token, then allocate a
        // fresh per-thread shutdown token so the old thread can never be un-stopped.
        self.encoding_shutdown.store(true, Ordering::Relaxed);
        let thread_shutdown = Arc::new(AtomicBool::new(false));
        self.encoding_shutdown = thread_shutdown.clone();

        let host = cpal::default_host();
        let device = if let Some(ref wanted_name) = self.selected_input_device {
            host.input_devices()
                .ok()
                .and_then(|mut iter| {
                    iter.find(|d| d.name().ok().as_deref() == Some(wanted_name.as_str()))
                })
                .or_else(|| host.default_input_device())
        } else {
            host.default_input_device()
        }
        .ok_or_else(|| "No input device available".to_string())?;

        let stream_config = select_input_config(&device)?;
        let hw_channels = stream_config.channels as usize;
        let hw_sample_rate = stream_config.sample_rate.0;

        // Lock-free SPSC ring between the real-time cpal capture callback and the
        // encoding thread — zero heap allocations and zero blocking inside the RT callback.
        let capture_capacity = ((hw_sample_rate as usize * hw_channels.max(1)) / 2).max(16_384);
        let capture_ring = Arc::new(SpscSampleRing::with_capacity_samples(capture_capacity));
        let capture_ring_rt = capture_ring.clone();
        let (wake_tx, wake_rx) = std::sync::mpsc::sync_channel::<()>(1);

        let err_fn = |err: cpal::StreamError| {
            log::error!("Audio input error: {}", err);
        };

        let stream = device
            .build_input_stream(
                &stream_config,
                move |data: &[f32], _: &cpal::InputCallbackInfo| {
                    let _ = capture_ring_rt.push_slice(data);
                    let _ = wake_tx.try_send(());
                },
                err_fn,
                None,
            )
            .map_err(|e| format!("Build input stream failed: {}", e))?;

        stream
            .play()
            .map_err(|e| format!("Play input stream failed: {}", e))?;

        self.input_stream = Some(stream);
        self.capture_effects.attach_android_voice_effects();

        let encoding_shutdown = thread_shutdown;
        let mic_level = self.mic_level.clone();
        let is_muted = self.is_muted.clone();
        std::thread::spawn(move || {
            let mut encoder = match opus_codec::Encoder::new(
                SAMPLE_RATE,
                opus_codec::Channels::Mono,
                opus_codec::Application::Audio,
            ) {
                Ok(e) => e,
                Err(e) => {
                    log::error!("Opus encoder init failed: {}", e);
                    return;
                }
            };
            if let Err(e) = encoder.set_bitrate(AUDIO_BITRATE_BPS) {
                log::warn!("Opus set_bitrate({}) failed: {}", AUDIO_BITRATE_BPS, e);
            }
            if let Err(e) = encoder.set_signal_voice() {
                log::warn!("Opus set_signal_voice failed: {}", e);
            }
            let mut raw_scratch = vec![0.0f32; 4096];
            let mut mono_scratch = Vec::with_capacity(OPUS_FRAME_SIZE * 2);
            let mut resampler = LinearResampler::new(hw_sample_rate, SAMPLE_RATE);
            let mut pcm_buffer = Vec::with_capacity(OPUS_FRAME_SIZE * 2);
            let mut output = vec![0u8; 4000];
            let mut track = track;
            let mut frame_index: u64 = 0;
            let mut was_muted = false;
            let mut current_group: Option<moq_lite::GroupProducer> = None;
            let mut pacer = GroupPacer::default();
            while wake_rx.recv().is_ok() {
                if encoding_shutdown.load(Ordering::Relaxed) {
                    break;
                }
                loop {
                    let n = capture_ring.drain_into(&mut raw_scratch, capture_ring.capacity());
                    if n == 0 {
                        break;
                    }
                    if encoding_shutdown.load(Ordering::Relaxed) {
                        break;
                    }
                    mono_scratch.clear();
                    downmix_to_mono(&raw_scratch[..n], hw_channels, &mut mono_scratch);
                    resampler.process_into(&mono_scratch, &mut pcm_buffer);
                    let mut read_pos = 0;
                    while pcm_buffer.len() - read_pos >= OPUS_FRAME_SIZE {
                        let frame = &pcm_buffer[read_pos..read_pos + OPUS_FRAME_SIZE];
                        let timestamp_us = frame_index * FRAME_DURATION_US;
                        frame_index += 1;
                        read_pos += OPUS_FRAME_SIZE;
                        if is_muted.load(Ordering::Relaxed) {
                            if !was_muted {
                                was_muted = true;
                                if let Some(mut g) = current_group.take() {
                                    let _ = g.finish();
                                }
                                pacer.reset();
                            }
                            mic_level.store(0.0f32.to_bits(), Ordering::Relaxed);
                            continue;
                        }
                        was_muted = false;
                        let peak = frame
                            .iter()
                            .fold(0.0f32, |acc, &s| acc.max(s.abs()));
                        mic_level.store(peak.to_bits(), Ordering::Relaxed);
                        let encoded = match encoder.encode_float(frame, &mut output) {
                            Ok(len) => &output[..len],
                            Err(e) => {
                                log::warn!("Opus encode error: {}", e);
                                continue;
                            }
                        };
                        let ts = encode_quic_varint(timestamp_us);
                        let mut payload = Vec::with_capacity(ts.len() + encoded.len());
                        payload.extend_from_slice(&ts);
                        payload.extend_from_slice(encoded);
                        if current_group.is_none() {
                            match track.append_group() {
                                Ok(g) => current_group = Some(g),
                                Err(e) => {
                                    log::warn!("Group open failed: {}, stopping encoding", e);
                                    return;
                                }
                            }
                        }
                        let write_result = current_group
                            .as_mut()
                            .map_or(Ok(()), |g| g.write_frame(payload));
                        if let Err(e) = write_result {
                            log::warn!("Track write failed: {}, stopping encoding", e);
                            if let Some(mut g) = current_group.take() {
                                let _ = g.finish();
                            }
                            return;
                        }
                        if pacer.on_frame_written()
                            && let Some(mut g) = current_group.take()
                        {
                            let _ = g.finish();
                        }
                    }
                    if read_pos > 0 {
                        pcm_buffer.drain(..read_pos);
                    }
                }
            }
            if let Some(mut g) = current_group.take() {
                let _ = g.finish();
            }
            mic_level.store(0.0f32.to_bits(), Ordering::Relaxed);
        });

        Ok(())
    }

    /// Ensure the single shared cpal output mixer stream is running.
    fn ensure_output_mixer(&mut self) -> Result<(), String> {
        use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
        if self.output_stream.is_some() {
            return Ok(());
        }
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| "No output device".to_string())?;
        let stream_config = select_output_config(&device)?;
        let out_channels = (stream_config.channels as usize).max(1);
        let out_rate = stream_config.sample_rate.0;

        let mixer_channels = self.mixer_channels.clone();
        let master_volume = self.master_volume.clone();
        let is_deafened = self.is_deafened.clone();

        // Preallocated buffers captured by the RT callback — zero allocations during playback.
        let mut mix_48k = vec![0.0f32; 16_384];
        let mut tmp_48k = vec![0.0f32; 16_384];
        let mut resampled = Vec::<f32>::with_capacity(16_384);
        let mut resampler = LinearResampler::new(SAMPLE_RATE, out_rate);

        let err_fn = |err: cpal::StreamError| {
            log::error!("Audio output mixer error: {}", err);
        };

        let stream = device
            .build_output_stream(
                &stream_config,
                move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                    let out_frames = data.len() / out_channels;
                    if out_frames == 0 {
                        return;
                    }
                    let Ok(channels_guard) = mixer_channels.try_lock() else {
                        data.fill(0.0);
                        return;
                    };
                    if channels_guard.is_empty() {
                        data.fill(0.0);
                        return;
                    }
                    let master = f32::from_bits(master_volume.load(Ordering::Relaxed));
                    let deafened = is_deafened.load(Ordering::Relaxed);

                    let max_out = if resampler.is_identity() {
                        out_frames
                    } else {
                        out_frames.min(resampled.capacity())
                    };
                    let needed_48k = resampler.input_frames_for(max_out).min(mix_48k.len());
                    if needed_48k > 0 {
                        mix_channels_48k(
                            &channels_guard,
                            needed_48k,
                            master,
                            deafened,
                            &mut mix_48k,
                            &mut tmp_48k,
                        );
                    }
                    drop(channels_guard);

                    if resampler.is_identity() {
                        let copy_frames = out_frames.min(needed_48k);
                        for (frame, &s) in data[..copy_frames * out_channels]
                            .chunks_exact_mut(out_channels)
                            .zip(mix_48k[..copy_frames].iter())
                        {
                            frame.fill(s);
                        }
                        if copy_frames < out_frames {
                            data[copy_frames * out_channels..].fill(0.0);
                        }
                    } else {
                        resampled.clear();
                        resampler.process_exact_into(
                            &mix_48k[..needed_48k],
                            max_out,
                            &mut resampled,
                        );
                        let copy_frames = out_frames.min(resampled.len());
                        for (frame, &s) in data[..copy_frames * out_channels]
                            .chunks_exact_mut(out_channels)
                            .zip(resampled[..copy_frames].iter())
                        {
                            frame.fill(s);
                        }
                        if copy_frames < out_frames {
                            data[copy_frames * out_channels..].fill(0.0);
                        }
                    }
                },
                err_fn,
                None,
            )
            .map_err(|e| format!("Build output mixer stream failed: {}", e))?;

        stream
            .play()
            .map_err(|e| format!("Play output mixer stream failed: {}", e))?;
        self.output_stream = Some(stream);
        Ok(())
    }

    fn start_subscribe(
        &mut self,
        pubkey: String,
        reply: oneshot::Sender<Result<(), String>>,
    ) {
        let Some(origin) = self.sub_origin.as_ref().cloned() else {
            let _ = reply.send(Err("Not connected".to_string()));
            return;
        };
        if let Some((_, prev_wait)) = self.pending_subscribes.remove(&pubkey) {
            prev_wait.abort();
        }
        let consumer = origin.consume();
        if let Some(broadcast_consumer) = consumer.get_broadcast(&pubkey) {
            let res = broadcast_consumer
                .subscribe_track(&moq_lite::Track::new("audio/data"))
                .map_err(|e| format!("Subscribe failed: {}", e))
                .and_then(|track| self.attach_subscriber(&pubkey, track));
            let _ = reply.send(res);
            return;
        }

        // Wait asynchronously for the MoQ broadcast ANNOUNCE (bounded to 5s) so
        // mute/leave/speaking commands keep flowing through the main engine loop.
        self.next_subscribe_id = self.next_subscribe_id.wrapping_add(1);
        let subscribe_id = self.next_subscribe_id;
        let session_gen = self.session_gen;
        let pubkey_wait = pubkey.clone();
        let tx = self.sub_complete_tx.clone();
        let wait_task = tokio::spawn(async move {
            let result = match tokio::time::timeout(
                std::time::Duration::from_secs(5),
                consumer.announced_broadcast(&pubkey_wait),
            )
            .await
            {
                Ok(Some(bc)) => bc
                    .subscribe_track(&moq_lite::Track::new("audio/data"))
                    .map_err(|e| format!("Subscribe failed: {}", e)),
                Ok(None) => Err("Broadcast not found".to_string()),
                Err(_) => Err("Timed out waiting for speaker broadcast".to_string()),
            };
            let _ = tx.send(PendingSubscribeComplete {
                session_gen,
                subscribe_id,
                pubkey: pubkey_wait,
                result,
                reply,
            });
        });
        self.pending_subscribes
            .insert(pubkey, (subscribe_id, wait_task.abort_handle()));
    }

    fn finish_pending_subscribe(&mut self, done: PendingSubscribeComplete) {
        if done.session_gen != self.session_gen {
            let _ = done.reply.send(Err("Session disconnected".to_string()));
            return;
        }
        let still_current = self
            .pending_subscribes
            .get(&done.pubkey)
            .is_some_and(|(id, _)| *id == done.subscribe_id);
        if !still_current {
            let _ = done.reply.send(Err("Subscribe cancelled".to_string()));
            return;
        }
        self.pending_subscribes.remove(&done.pubkey);
        let outcome = done
            .result
            .and_then(|track| self.attach_subscriber(&done.pubkey, track));
        let _ = done.reply.send(outcome);
    }

    fn attach_subscriber(
        &mut self,
        pubkey: &str,
        track_consumer: moq_lite::TrackConsumer,
    ) -> Result<(), String> {
        self.ensure_output_mixer()?;

        let ring_buf: Arc<SpscSampleRing> =
            Arc::new(SpscSampleRing::with_capacity_samples(RING_BUFFER_MAX_SAMPLES));

        let gain_atom = {
            let mut volumes = self
                .participant_volumes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            volumes
                .entry(pubkey.to_string())
                .or_insert_with(|| Arc::new(AtomicU32::new(1.0f32.to_bits())))
                .clone()
        };

        {
            let mut channels = self
                .mixer_channels
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            channels.retain(|c| c.pubkey != pubkey);
            channels.push(MixerChannel {
                pubkey: pubkey.to_string(),
                ring: ring_buf.clone(),
                gain: gain_atom,
            });
        }

        let ring_buf_dec = ring_buf.clone();
        let mixer_channels_dec = self.mixer_channels.clone();
        let levels_map = self.participant_levels.clone();
        let last_frame_map = self.last_frame_ms.clone();
        let pubkey_for_level = pubkey.to_string();
        let decode_task = tokio::spawn(async move {
            struct MixerChannelCleanupGuard {
                mixer_channels: Arc<StdMutex<Vec<MixerChannel>>>,
                ring: Arc<SpscSampleRing>,
                levels_map: Arc<StdMutex<HashMap<String, f32>>>,
                last_frame_map: Arc<StdMutex<HashMap<String, f64>>>,
                pubkey: String,
            }
            impl Drop for MixerChannelCleanupGuard {
                fn drop(&mut self) {
                    let mut removed = false;
                    if let Ok(mut channels) = self.mixer_channels.lock() {
                        let before = channels.len();
                        channels.retain(|c| !Arc::ptr_eq(&c.ring, &self.ring));
                        removed = channels.len() < before;
                    }
                    if removed {
                        if let Ok(mut map) = self.levels_map.lock() {
                            map.remove(&self.pubkey);
                        }
                        if let Ok(mut map) = self.last_frame_map.lock() {
                            map.remove(&self.pubkey);
                        }
                    }
                }
            }
            let _cleanup_guard = MixerChannelCleanupGuard {
                mixer_channels: mixer_channels_dec,
                ring: ring_buf_dec.clone(),
                levels_map: levels_map.clone(),
                last_frame_map: last_frame_map.clone(),
                pubkey: pubkey_for_level.clone(),
            };
            let mut decoder =
                match opus_codec::Decoder::new(SAMPLE_RATE, opus_codec::Channels::Mono) {
                Ok(d) => d,
                Err(e) => {
                    log::error!("Opus decoder init failed: {}", e);
                    return;
                }
            };
            let mut track = track_consumer;
            let mut output = vec![0f32; MAX_DECODE_SAMPLES];
            // Publishers batch `FRAMES_PER_GROUP` (50) 20ms Opus frames per MoQ group;
            // drain every frame of every group via `next_group()` -> `group.read_frame()`
            // rather than `track.read_frame()`, which only yields frame 0 of each group.
            loop {
                match track.next_group().await {
                    Ok(Some(mut group)) => loop {
                        match group.read_frame().await {
                            Ok(Some(frame)) => {
                                match decode_with_fallback(&mut decoder, &frame, &mut output) {
                                    Ok(len) => {
                                        if let Ok(mut map) = last_frame_map.lock() {
                                            map.insert(pubkey_for_level.clone(), now_unix_ms());
                                        }
                                        let peak = output[..len]
                                            .iter()
                                            .fold(0.0f32, |acc, &s| acc.max(s.abs()));
                                        if let Ok(mut map) = levels_map.lock() {
                                            map.insert(pubkey_for_level.clone(), peak);
                                        }
                                        let accepted = ring_buf_dec.push_slice(&output[..len]);
                                        if accepted < len {
                                            log::debug!(
                                                "Nests: playback ring full, dropped {} samples",
                                                len - accepted
                                            );
                                        }
                                    }
                                    Err(e) => {
                                        log::warn!("Opus decode error: {}", e);
                                    }
                                }
                            }
                            Ok(None) => break,
                            Err(e) => {
                                log::warn!("Group frame read error: {}", e);
                                break;
                            }
                        }
                    },
                    Ok(None) => break,
                    Err(e) => {
                        log::warn!("Track group read error: {}", e);
                        break;
                    }
                }
            }
        });

        replace_subscriber(
            &mut self.subscribers,
            pubkey,
            SubState {
                _decode_task: decode_task.abort_handle(),
            },
        );

        Ok(())
    }

    fn do_disconnect(&mut self) {
        self.session_gen = self.session_gen.wrapping_add(1);
        for (_, handle) in self.pending_subscribes.drain().map(|(_, v)| v) {
            handle.abort();
        }
        self.close_input_stream();
        self.output_stream = None;
        self.publishing_armed = false;
        self.jwt_refresh_tracker.on_disconnected();
        self.cliff_detector.reset();
        self.jwt_refresh_due.store(false, Ordering::Release);
        self.reconnect_requested.store(false, Ordering::Release);
        self.teardown_local_broadcast();
        if let Some(announce) = self.announce_task.take() {
            announce.abort();
        }
        for sub in self.subscribers.values() {
            sub._decode_task.abort();
        }
        self.subscribers.clear();
        if let Ok(mut channels) = self.mixer_channels.lock() {
            channels.clear();
        }
        if let Ok(mut map) = self.participant_levels.lock() {
            map.clear();
        }
        if let Ok(mut map) = self.participant_volumes.lock() {
            map.clear();
        }
        if let Ok(mut set) = self.announced_participants.lock() {
            set.clear();
        }
        if let Ok(mut map) = self.last_frame_ms.lock() {
            map.clear();
        }
        self.moq_session = None;
        self.pub_origin = None;
        self.sub_origin = None;
        self.local_pubkey = None;
        if let Some(ep) = self.quic_endpoint.take() {
            ep.close(0u32.into(), b"disconnect");
        }
    }
}

// ---------------------------------------------------------------------------
// Bridge registry
// ---------------------------------------------------------------------------

/// Live bridges by publisher id.
///
/// `mod.rs`'s `get_bridge` creates a bridge — and spawns the
/// bridge's engine thread and runtime — on every miss, so a read-only poll
/// for a publisher that never connected (or was disconnected and removed)
/// leaks one engine per polled id. Read-only pollers must use
/// [`bridge_or_none`]; mutating entry points may use [`bridge_or_create`].
static BRIDGES: OnceLock<StdMutex<HashMap<String, NativeBridge>>> = OnceLock::new();

fn bridges() -> &'static StdMutex<HashMap<String, NativeBridge>> {
    BRIDGES.get_or_init(|| StdMutex::new(HashMap::new()))
}

/// The bridge for `publisher_id`, created on first use.
pub fn bridge_or_create(publisher_id: &str) -> NativeBridge {
    bridges()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(publisher_id.to_string())
        .or_default()
        .clone()
}

/// The bridge for `publisher_id` if one was ever created — `None` otherwise.
/// The lookup for read-only pollers: it never spawns an engine.
pub fn bridge_or_none(publisher_id: &str) -> Option<NativeBridge> {
    bridges()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(publisher_id)
        .cloned()
}

/// Forget the bridge for `publisher_id` (after a disconnect).
pub fn remove_bridge(publisher_id: &str) {
    bridges()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(publisher_id);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mic_is_never_opened_while_muted() {
        // A publisher that starts muted (the default) arms without touching
        // the input device — whatever else is true.
        assert_eq!(
            decide_open_input(/*is_muted=*/ true, /*armed=*/ true, /*input_stream_open=*/ false),
            MicDecision::KeepClosed
        );
        assert_eq!(decide_open_input(true, false, false), MicDecision::KeepClosed);
        assert_eq!(decide_open_input(true, true, true), MicDecision::KeepClosed);
    }

    #[test]
    fn first_unmute_opens_the_mic_for_an_armed_publisher() {
        // StartPublishing while muted left `publishing_armed` set with no
        // stream; the user's unmute is what opens the device.
        assert_eq!(decide_open_input(false, true, false), MicDecision::OpenInput);
    }

    #[test]
    fn unmute_leaves_the_device_alone_for_listeners_and_open_streams() {
        // Not armed: a listener unmuting, or a publisher after
        // StopPublishing / Disconnect.
        assert_eq!(decide_open_input(false, false, false), MicDecision::KeepClosed);
        // Mid-session mute → unmute: the stream is already open and the
        // encoding thread resumes on the flag; no second stream.
        assert_eq!(decide_open_input(false, true, true), MicDecision::KeepClosed);
    }

    #[test]
    fn input_opens_exactly_when_unmuted_armed_and_closed() {
        for is_muted in [false, true] {
            for armed in [false, true] {
                for input_stream_open in [false, true] {
                    let expected = if !is_muted && armed && !input_stream_open {
                        MicDecision::OpenInput
                    } else {
                        MicDecision::KeepClosed
                    };
                    assert_eq!(
                        decide_open_input(is_muted, armed, input_stream_open),
                        expected,
                        "is_muted={is_muted} armed={armed} open={input_stream_open}"
                    );
                }
            }
        }
    }

    #[test]
    fn quic_varint_encode_known_vectors() {
        // 1-byte range [0, 63]
        assert_eq!(encode_quic_varint(0), vec![0x00]);
        assert_eq!(encode_quic_varint(63), vec![0x3F]);
        // 2-byte range [64, 2^14)
        assert_eq!(encode_quic_varint(64), vec![0x40, 0x40]);
        assert_eq!(encode_quic_varint(16383), vec![0x7F, 0xFF]);
        // 4-byte range [2^14, 2^30)
        assert_eq!(encode_quic_varint(20000), vec![0x80, 0x00, 0x4E, 0x20]);
        assert_eq!(encode_quic_varint(1_000_000), vec![0x80, 0x0F, 0x42, 0x40]);
        // 8-byte range [2^30, 2^62): 2^30 = 0x40000000 → 62-bit payload
        // 00..40 00 00 00 after the 0xC0 prefix.
        assert_eq!(
            encode_quic_varint(1 << 30),
            vec![0xC0, 0x00, 0x00, 0x00, 0x40, 0x00, 0x00, 0x00]
        );
        assert_eq!(
            encode_quic_varint(u64::MAX >> 2),
            vec![0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]
        );
    }

    #[test]
    fn quic_varint_strip_round_trip() {
        let opus = [0xF1, 0xB8, 0x4C, 0x00, 0x11, 0x42];
        for ts in [0u64, 63, 64, 20_000, 1_000_000, 1 << 30] {
            let mut frame = encode_quic_varint(ts);
            frame.extend_from_slice(&opus);
            assert_eq!(
                strip_quic_varint_prefix(&frame),
                &opus,
                "round trip failed for ts={ts}"
            );
        }
        // Malformed: varint header would overrun the payload — pass through
        // unchanged (surface rather than mask), as the reference stripper does.
        assert_eq!(strip_quic_varint_prefix(&[0x80, 0x00]), &[0x80, 0x00]);
        assert_eq!(strip_quic_varint_prefix(&[0xC0]), &[0xC0]);
        assert_eq!(strip_quic_varint_prefix(&[]), &[] as &[u8]);
    }

    #[test]
    fn quic_varint_strip_matches_reference_logic() {
        // Port of the reference listener's legacy-prefix stripper
        // (its frame stripping, including its Kotlin
        // sign-extension semantics for the 2-bit length tag). Our stripper
        // must agree with it on every leading byte value.
        fn reference_strip(payload: &[u8]) -> &[u8] {
            if payload.is_empty() {
                return payload;
            }
            // Kotlin: (payload[0].toInt() ushr 6) and 0x3 — sign-extended
            // byte, unsigned shift, mask. Equivalent to u8 top-2-bits here.
            let tag = ((payload[0] as i8 as i32) >> 6) & 0x3;
            let varint_len = 1usize << tag;
            if payload.len() < varint_len {
                return payload;
            }
            &payload[varint_len..]
        }
        let opus = [0xAA, 0xBB, 0xCC];
        for first_byte in 0u8..=255 {
            let mut frame = vec![first_byte, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08];
            frame.extend_from_slice(&opus);
            assert_eq!(
                strip_quic_varint_prefix(&frame),
                reference_strip(&frame),
                "divergence on leading byte 0x{first_byte:02X}"
            );
        }
    }

    /// Deterministic pseudo-noise frame: unlike a pure sine, noise keeps
    /// the encoder from collapsing the packet to a handful of bytes, so
    /// the TOC-stripped interpretation is reliably invalid (see
    /// `decode_with_fallback_*` below).
    fn noisy_opus_packet() -> Vec<u8> {
        let mut encoder = opus_codec::Encoder::new(
            SAMPLE_RATE,
            opus_codec::Channels::Mono,
            opus_codec::Application::Audio,
        )
        .expect("encoder init");
        let mut seed = 0x1234_5678u32;
        let pcm: Vec<f32> = (0..OPUS_FRAME_SIZE)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                ((seed >> 8) as f32 / 8_388_608.0 - 1.0) * 0.5
            })
            .collect();
        let mut packet = vec![0u8; 1024];
        let n = encoder.encode_float(&pcm, &mut packet).expect("encode");
        assert!(n > 8, "fixture packet too small to exercise stripping");
        packet.truncate(n);
        packet
    }

    #[test]
    fn decode_with_fallback_accepts_prefixed_and_bare_packets() {
        let packet = noisy_opus_packet();
        let mut output = vec![0f32; MAX_DECODE_SAMPLES];

        // Normal path: a varint-prefixed frame decodes via the stripped
        // (conforming) interpretation.
        let mut frame = encode_quic_varint(1_234_567);
        frame.extend_from_slice(&packet);
        let mut decoder =
            opus_codec::Decoder::new(SAMPLE_RATE, opus_codec::Channels::Mono).unwrap();
        let len = decode_with_fallback(&mut decoder, &frame, &mut output)
            .expect("varint-prefixed frame must decode");
        assert_eq!(len, OPUS_FRAME_SIZE);

        // Bare-packet path (old desktop builds): the stripper eats the
        // TOC byte, corrupting the primary interpretation. Precondition
        // check first, so the fallback below is genuinely exercised
        // rather than passing through the primary path.
        let stripped = strip_quic_varint_prefix(&packet);
        let mut probe = opus_codec::Decoder::new(SAMPLE_RATE, opus_codec::Channels::Mono).unwrap();
        assert!(
            probe.decode_float(stripped, &mut output, false).is_err(),
            "fixture must fail the stripped interpretation, otherwise the \
             bare fallback is not exercised by this test"
        );
        let mut decoder =
            opus_codec::Decoder::new(SAMPLE_RATE, opus_codec::Channels::Mono).unwrap();
        let len = decode_with_fallback(&mut decoder, &packet, &mut output)
            .expect("bare packet must decode via the fallback retry");
        assert_eq!(len, OPUS_FRAME_SIZE);
    }

    #[test]
    fn decode_with_fallback_drops_frames_invalid_under_both_interpretations() {
        let mut decoder =
            opus_codec::Decoder::new(SAMPLE_RATE, opus_codec::Channels::Mono).unwrap();
        let mut output = vec![0f32; MAX_DECODE_SAMPLES];

        // Garbage with a strippable prefix (leading 0xFF → 8-byte varint):
        // both the stripped and the bare interpretation must be rejected
        // (TOC 0xFF declares more frames than the packet holds).
        let frame = [0xFFu8; 32];
        let err = decode_with_fallback(&mut decoder, &frame, &mut output)
            .expect_err("garbage must fail both interpretations");
        assert!(err.bare.is_some(), "the bare retry must have been attempted");

        // No-op strip (leading 0xFF announces an 8-byte varint but the
        // frame is 7 bytes): the retry is skipped, not duplicated —
        // `bare` stays `None` and the single error surfaces. The frame is
        // still invalid under that single interpretation (the TOC's
        // c=3 coding declares 255 frames in 5 remaining bytes).
        let err = decode_with_fallback(&mut decoder, &[0xFF; 7], &mut output)
            .expect_err("malformed frame must fail");
        assert!(err.bare.is_none(), "no retry when nothing was stripped");
    }

    #[test]
    fn group_pacer_boundaries() {
        let mut pacer = GroupPacer::default();
        // No finish before the boundary.
        for i in 1..FRAMES_PER_GROUP {
            assert!(!pacer.on_frame_written(), "premature finish at frame {i}");
        }
        // Exactly at the boundary.
        assert!(pacer.on_frame_written());
        // Counter reset — the next window starts fresh.
        for i in 1..FRAMES_PER_GROUP {
            assert!(!pacer.on_frame_written(), "premature finish at frame {i}");
        }
        assert!(pacer.on_frame_written());
        // Mute-edge reset: an out-of-band group close zeroes the counter.
        pacer.reset();
        for i in 1..FRAMES_PER_GROUP {
            assert!(!pacer.on_frame_written(), "premature finish at frame {i}");
        }
        assert!(pacer.on_frame_written());
    }

    #[test]
    fn timestamp_clock_advances_across_muted_frames() {
        // The encoding thread derives timestamps as
        // `frame_index * FRAME_DURATION_US`, advancing the index on every
        // consumed 960-sample frame INCLUDING muted ones — so a mute gap is
        // a real wall-clock gap. 20 ms per frame, 50 fps.
        let frame_index_after = |frames: u64| frames * FRAME_DURATION_US;
        // 1 s of speech = 50 frames = 1_000_000 µs.
        assert_eq!(frame_index_after(50), 1_000_000);
        // A 3 s mute window between two speech bursts: timestamps jump by
        // the muted duration rather than continuing contiguously.
        let before_mute = frame_index_after(50);
        let after_mute = frame_index_after(50 + 150); // +3 s of muted frames
        assert_eq!(after_mute - before_mute, 150 * FRAME_DURATION_US);
    }

    #[test]
    fn publish_start_checks_the_track_before_anything_else() {
        // No track: an error for every mute/armed combination — never a
        // muted "armed" success, and never an open microphone.
        for is_muted in [false, true] {
            for armed in [false, true] {
                assert_eq!(
                    decide_publish_start(/*has_track=*/ false, is_muted, armed),
                    PublishStart::MissingTrack,
                    "is_muted={is_muted} armed={armed}"
                );
            }
        }
    }

    #[test]
    fn publish_start_opens_the_mic_only_for_an_unmuted_armed_publisher() {
        assert_eq!(decide_publish_start(true, true, true), PublishStart::KeepMicClosed);
        assert_eq!(decide_publish_start(true, false, true), PublishStart::OpenInput);
        assert_eq!(decide_publish_start(true, false, false), PublishStart::KeepMicClosed);
        assert_eq!(decide_publish_start(true, true, false), PublishStart::KeepMicClosed);
    }

    #[test]
    fn replace_entry_hands_the_displaced_value_over_exactly_once() {
        let mut map: HashMap<String, usize> = HashMap::new();
        let mut displaced: Vec<usize> = Vec::new();
        replace_entry(&mut map, "pk", 1, |old| displaced.push(old));
        assert!(displaced.is_empty(), "nothing to displace on a first insert");
        replace_entry(&mut map, "pk", 2, |old| displaced.push(old));
        replace_entry(&mut map, "other", 3, |old| displaced.push(old));
        assert_eq!(displaced, vec![1], "only the entry under the same key");
        assert_eq!(map["pk"], 2);
        assert_eq!(map["other"], 3);
    }

    #[test]
    fn replacing_a_tracked_task_aborts_the_displaced_one() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("test runtime");
        let _entered = rt.enter();

        let (finished, mut finished_rx) = mpsc::unbounded_channel::<&'static str>();
        let spawn_waiter = |name: &'static str| {
            let finished = finished.clone();
            let join = tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
                let _ = finished.send(name);
            });
            let abort = join.abort_handle();
            (join, abort)
        };

        let mut tasks: HashMap<String, tokio::task::AbortHandle> = HashMap::new();
        let (first_join, first) = spawn_waiter("first");
        replace_entry(&mut tasks, "pk", first, |displaced| displaced.abort());

        // The same publisher subscribes again: the displaced task is
        // aborted (a dropped handle would have left it running) and the
        // entry tracks the replacement.
        let (_second_join, second) = spawn_waiter("second");
        replace_entry(&mut tasks, "pk", second, |displaced| displaced.abort());
        assert!(!tasks["pk"].is_finished());

        rt.block_on(async {
            let err = first_join
                .await
                .expect_err("an aborted task cannot run to completion");
            assert!(err.is_cancelled());
            // The sleeper was cancelled and the replacement is still
            // sleeping: nothing reported completion.
            assert!(finished_rx.try_recv().is_err());
        });
    }

    #[test]
    fn spsc_ring_is_fifo_across_wraparound() {
        let ring = SpscSampleRing::with_capacity_samples(8);
        assert_eq!(ring.capacity(), 8);
        let mut out = [0.0f32; 4];
        // Empty: nothing to read, shortfall zero-filled.
        assert!(ring.is_empty());
        assert_eq!(ring.drain_into(&mut out, 8), 0);
        assert_eq!(out, [0.0; 4]);

        // Three in, three out per pass: both indices wrap several times.
        let mut next_pushed = 0.0f32;
        let mut next_expected = 1.0f32;
        for _ in 0..20 {
            let frame = [next_pushed + 1.0, next_pushed + 2.0, next_pushed + 3.0];
            next_pushed += 3.0;
            assert_eq!(ring.push_slice(&frame), 3);
            let got = ring.drain_into(&mut out, 8);
            assert_eq!(got, 3);
            for slot in &out[..got] {
                assert_eq!(*slot, next_expected);
                next_expected += 1.0;
            }
            assert!(ring.is_empty());
        }
        assert_eq!(next_expected, next_pushed + 1.0);
    }

    #[test]
    fn spsc_ring_rejects_beyond_capacity_and_recovers() {
        let ring = SpscSampleRing::with_capacity_samples(4);
        assert_eq!(ring.capacity(), 4);
        assert_eq!(ring.push_slice(&[1.0, 2.0, 3.0]), 3);
        // One slot free: the rest of the frame is dropped, immediately.
        assert_eq!(ring.push_slice(&[4.0, 5.0, 6.0]), 1);
        assert!(ring.is_full());
        assert_eq!(ring.push_slice(&[7.0]), 0, "a full ring accepts nothing");

        let mut out = [0.0f32; 3];
        assert_eq!(ring.drain_into(&mut out, 4), 3);
        assert_eq!(out, [1.0, 2.0, 3.0]);
        // The one sample left is read alone; the shortfall is zero-filled.
        assert_eq!(ring.drain_into(&mut out, 4), 1);
        assert_eq!(out, [4.0, 0.0, 0.0]);
        assert!(ring.is_empty());
        // Room again.
        assert_eq!(ring.push_slice(&[8.0, 9.0]), 2);
    }

    #[test]
    fn spsc_ring_cap_drops_the_oldest_audio() {
        let ring = SpscSampleRing::with_capacity_samples(16);
        assert_eq!(ring.push_slice(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]), 6);
        let mut out = [0.0f32; 6];
        // Buffered above the cap: the front goes so playback stays near live.
        assert_eq!(ring.drain_into(&mut out, 4), 4);
        assert_eq!(out, [3.0, 4.0, 5.0, 6.0, 0.0, 0.0]);
        assert!(ring.is_empty());
        // Under the cap nothing is dropped.
        assert_eq!(ring.push_slice(&[7.0, 8.0]), 2);
        assert_eq!(ring.drain_into(&mut out, 4), 2);
        assert_eq!(out, [7.0, 8.0, 0.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn spsc_ring_load_loop_keeps_order_and_bounds() {
        let ring = SpscSampleRing::with_capacity_samples(RING_BUFFER_MAX_SAMPLES);
        assert_eq!(ring.capacity(), 32_768);
        // The real cadence: 960-sample frames in (50/s), 480-sample pulls
        // out (100/s). The buffer fills to the cap, the cap then sheds the
        // front — and the producer is never blocked, never panics.
        let mut frame = [0.0f32; OPUS_FRAME_SIZE];
        let mut out = [0.0f32; OPUS_FRAME_SIZE / 2];
        let mut next_value = 0.0f32;
        let mut last_read = 0.0f32;
        for _ in 0..2_000 {
            for slot in frame.iter_mut() {
                next_value += 1.0;
                *slot = next_value;
            }
            let accepted = ring.push_slice(&frame);
            assert!(accepted <= OPUS_FRAME_SIZE);
            let got = ring.drain_into(&mut out, RING_BUFFER_MAX_SAMPLES);
            assert!(got <= out.len());
            for slot in &out[..got] {
                assert!(*slot > last_read, "samples must come out in order");
                last_read = *slot;
            }
            assert!(ring.len() <= ring.capacity());
        }
        // The cap engaged (otherwise ~960k samples would be buffered, far
        // more than the capacity) and every sample read was still in order.
        assert_eq!(next_value, 2_000.0 * OPUS_FRAME_SIZE as f32);
        assert!(last_read > 0.0);
    }

    #[test]
    fn spsc_ring_across_threads_delivers_every_sample_in_order() {
        const TOTAL: usize = 2_000_000;
        let ring = Arc::new(SpscSampleRing::with_capacity_samples(9600));
        let producer_ring = Arc::clone(&ring);

        let producer = std::thread::spawn(move || {
            let mut frame = [0.0f32; OPUS_FRAME_SIZE];
            let mut value = 0.0f32;
            let mut sent = 0usize;
            while sent < TOTAL {
                let frame_len = OPUS_FRAME_SIZE.min(TOTAL - sent);
                for slot in &mut frame[..frame_len] {
                    value += 1.0;
                    *slot = value;
                }
                // Wait for room instead of dropping, so every sample must
                // arrive (`len()` is the producer's conservative view).
                while producer_ring.capacity() - producer_ring.len() < frame_len {
                    std::thread::yield_now();
                }
                assert_eq!(producer_ring.push_slice(&frame[..frame_len]), frame_len);
                sent += frame_len;
            }
        });
        let consumer = std::thread::spawn(move || {
            // 240 does not divide 960: reads straddle frame boundaries.
            let mut out = [0.0f32; 240];
            let mut expected = 0.0f32;
            let mut received = 0usize;
            while received < TOTAL {
                let got = ring.drain_into(&mut out, usize::MAX);
                for slot in &out[..got] {
                    expected += 1.0;
                    assert_eq!(*slot, expected, "a sample was lost, duplicated or reordered");
                }
                received += got;
            }
        });
        producer.join().expect("producer thread");
        consumer.join().expect("consumer thread");
    }

    #[test]
    fn downmix_to_mono_averages_channels() {
        let mut out = Vec::new();
        downmix_to_mono(&[0.5, -0.5, 1.0, 0.0], 2, &mut out);
        assert_eq!(out, vec![0.0, 0.5]);

        out.clear();
        downmix_to_mono(&[0.25, -0.75], 1, &mut out);
        assert_eq!(out, vec![0.25, -0.75]);
    }

    #[test]
    fn linear_resampler_converts_44100_to_48000_and_back() {
        let mut up = LinearResampler::new(44_100, 48_000);
        let input: Vec<f32> = (0..441).map(|i| (i as f32) / 441.0).collect();
        let mut out = Vec::new();
        up.process_into(&input, &mut out);
        assert!((out.len() as i32 - 480).abs() <= 2, "got {} samples", out.len());

        let mut down = LinearResampler::new(48_000, 44_100);
        let mut back = Vec::new();
        down.process_into(&out, &mut back);
        assert!((back.len() as i32 - 441).abs() <= 2, "got {} samples", back.len());
    }

    #[test]
    fn linear_resampler_callback_chunking_has_zero_sample_loss_across_rates() {
        let freq = 440.0_f64;
        let in_rate = 48_000_u32;

        // Exercise downsampling (44.1 kHz), identity (48 kHz), upsampling (96 kHz),
        // odd-frame upsampling (511 @ 96 kHz, exercises carryover tail buffer every
        // other callback), and non-integer upsampling (88.2 kHz).
        for (out_rate, out_frames, callbacks) in [
            (44_100_u32, 512_usize, 200_usize),
            (48_000_u32, 512_usize, 200_usize),
            (96_000_u32, 512_usize, 200_usize),
            (96_000_u32, 511_usize, 200_usize),
            (88_200_u32, 512_usize, 200_usize),
        ] {
            let mut resampler = LinearResampler::new(in_rate, out_rate);
            let mut in_cursor: usize = 0;
            let mut in_chunk = Vec::<f32>::with_capacity(4096);
            let mut out_buf = Vec::<f32>::with_capacity(out_frames);
            let cap_before = out_buf.capacity();
            let ptr_before = out_buf.as_ptr();
            let mut all_out = Vec::with_capacity(out_frames * callbacks);

            for _ in 0..callbacks {
                let needed = resampler.input_frames_for(out_frames);
                in_chunk.clear();
                for _ in 0..needed {
                    let s = (2.0
                        * std::f64::consts::PI
                        * freq
                        * (in_cursor as f64)
                        / (in_rate as f64))
                        .sin() as f32;
                    in_chunk.push(s);
                    in_cursor += 1;
                }
                out_buf.clear();
                resampler.process_exact_into(&in_chunk, out_frames, &mut out_buf);
                assert_eq!(
                    out_buf.len(),
                    out_frames,
                    "rate={out_rate} frames={out_frames} must emit exact callback length"
                );
                assert_eq!(out_buf.capacity(), cap_before, "RT buffer must not reallocate");
                assert_eq!(out_buf.as_ptr(), ptr_before, "RT buffer must not move");
                all_out.extend_from_slice(&out_buf);
            }

            let total_out = callbacks * out_frames;
            assert_eq!(all_out.len(), total_out);

            let step = (in_rate as f64) / (out_rate as f64);
            let expected_in = (total_out as f64) * step;
            assert!(
                ((in_cursor as f64) - expected_in).abs() <= 1.0,
                "rate={out_rate} frames={out_frames}: consumed {in_cursor} input frames, expected ~{expected_in:.2}"
            );

            // Verify waveform phase continuity across all 200 callbacks (zero dropped
            // samples or discontinuities at chunk boundaries).
            let max_err = all_out
                .iter()
                .enumerate()
                .skip(2)
                .map(|(n, &y)| {
                    let u = if in_rate == out_rate {
                        n as f64
                    } else {
                        (n as f64) * step - 1.0
                    };
                    let expected =
                        (2.0 * std::f64::consts::PI * freq * u / (in_rate as f64)).sin() as f32;
                    (y - expected).abs()
                })
                .fold(0.0_f32, f32::max);
            assert!(
                max_err < 0.002,
                "rate={out_rate} frames={out_frames}: waveform phase error {max_err} indicates sample drop"
            );
        }
    }

    #[test]
    fn quic_transport_config_has_hardened_settings_and_keeps_50_frames_per_group() {
        assert_eq!(FRAMES_PER_GROUP, 50);
        let transport = build_quic_transport_config().expect("hardened QUIC transport config");
        let debug = format!("{transport:?}");
        assert!(
            debug.contains("keep_alive_interval: Some(5s)"),
            "expected 5s keep_alive_interval, got: {debug}"
        );
        assert!(
            debug.contains("max_idle_timeout: Some(30000)"),
            "expected 30s (30000ms) max_idle_timeout, got: {debug}"
        );
        assert!(
            debug.contains("mtu_discovery_config: None"),
            "expected mtu_discovery_config: None, got: {debug}"
        );
        assert!(
            debug.contains("max_concurrent_uni_streams: 1024"),
            "expected max_concurrent_uni_streams: 1024, got: {debug}"
        );
    }

    #[test]
    fn soft_clip_bounds_and_preserves_unity_range() {
        assert!((soft_clip(0.5) - 0.5).abs() < 1e-6);
        assert!((soft_clip(-0.8) - (-0.8)).abs() < 1e-6);
        assert!(soft_clip(3.0) <= 1.0 && soft_clip(3.0) > 0.9);
        assert!(soft_clip(-3.0) >= -1.0 && soft_clip(-3.0) < -0.9);
    }

    #[test]
    fn shared_mixer_applies_speaker_gain_master_and_deafen() {
        let r1 = Arc::new(SpscSampleRing::with_capacity_samples(64));
        let r2 = Arc::new(SpscSampleRing::with_capacity_samples(64));
        r1.push_slice(&[0.4, 0.4, 0.4, 0.4]);
        r2.push_slice(&[0.2, 0.2, 0.2, 0.2]);
        let channels = vec![
            MixerChannel {
                pubkey: "aa".repeat(32),
                ring: r1.clone(),
                gain: Arc::new(AtomicU32::new(1.0f32.to_bits())),
            },
            MixerChannel {
                pubkey: "bb".repeat(32),
                ring: r2.clone(),
                gain: Arc::new(AtomicU32::new(0.5f32.to_bits())),
            },
        ];
        let mut mix = [0.0f32; 4];
        let mut tmp = [0.0f32; 4];
        mix_channels_48k(&channels, 4, 1.0, false, &mut mix, &mut tmp);
        // 0.4 * 1.0 + 0.2 * 0.5 = 0.5
        for s in mix {
            assert!((s - 0.5).abs() < 1e-5, "expected 0.5, got {s}");
        }

        // Deafen drains rings (so audio doesn't buffer up) while outputting silence.
        r1.push_slice(&[0.8, 0.8]);
        mix_channels_48k(&channels, 2, 1.0, true, &mut mix, &mut tmp);
        assert_eq!(&mix[..2], &[0.0, 0.0]);
        assert!(r1.is_empty());
    }

    #[test]
    fn is_hex_pubkey_validates_64_hex_chars() {
        assert!(is_hex_pubkey(&"ab".repeat(32)));
        assert!(!is_hex_pubkey("catalog.json"));
        assert!(!is_hex_pubkey("audio/data"));
        assert!(!is_hex_pubkey(&"zz".repeat(32)));
    }

    #[tokio::test]
    async fn moq_multi_frame_group_drains_all_frames_not_just_frame_zero() {
        let mut producer = moq_lite::Track::new("audio").produce();
        let mut consumer = producer.consume();

        // Publish 2 groups of 50 frames each (matching publisher FRAMES_PER_GROUP = 50).
        let mut expected_frames: Vec<Vec<u8>> = Vec::new();
        for g in 0u8..2 {
            let mut group = producer.append_group().expect("append group");
            for f in 0u8..50 {
                let payload = vec![g, f];
                expected_frames.push(payload.clone());
                group.write_frame(payload).expect("write frame");
            }
            let _ = group.finish();
        }
        let _ = producer.finish();

        let mut received: Vec<Vec<u8>> = Vec::new();
        while let Ok(Some(mut group)) = consumer.next_group().await {
            while let Ok(Some(frame)) = group.read_frame().await {
                received.push(frame.to_vec());
            }
        }
        assert_eq!(
            received.len(),
            100,
            "every frame in every multi-frame MoQ group must be consumed"
        );
        assert_eq!(received, expected_frames);
    }

    #[test]
    fn validate_public_https_url_blocks_ssrf_and_allows_public() {
        assert!(validate_public_https_url("https://moq.nostrnests.com:4443").is_ok());
        assert!(validate_public_https_url("https://1.1.1.1:4443").is_ok());
        assert!(validate_public_https_url("http://moq.nostrnests.com:4443").is_err());
        assert!(validate_public_https_url("https://user:pass@moq.nostrnests.com").is_err());
        assert!(validate_public_https_url("https://127.0.0.1:4443").is_err());
        assert!(validate_public_https_url("https://10.0.0.1:4443").is_err());
        assert!(validate_public_https_url("https://169.254.169.254").is_err());
        assert!(validate_public_https_url("https://192.168.1.5").is_err());
        assert!(validate_public_https_url("https://100.64.0.1").is_err());
        assert!(validate_public_https_url("https://[::1]:4443").is_err());
        assert!(validate_public_https_url("https://[fd00::1]:4443").is_err());
        assert!(validate_public_https_url("https://[fe80::1]:4443").is_err());
        assert!(validate_public_https_url("https://[::ffff:127.0.0.1]:4443").is_err());
        assert!(validate_public_https_url("https://localhost:4443").is_err());
        assert!(validate_public_https_url("https://relay.internal:4443").is_err());
        assert!(validate_public_https_url("https://intranet:4443").is_err());
    }

    #[test]
    fn validate_resolved_addrs_rejects_private_and_empty() {
        assert!(validate_resolved_addrs(vec![]).is_err());
        let public = std::net::SocketAddr::new(
            std::net::IpAddr::V4(std::net::Ipv4Addr::new(93, 184, 216, 34)),
            4443,
        );
        let private = std::net::SocketAddr::new(
            std::net::IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, 2)),
            4443,
        );
        assert_eq!(validate_resolved_addrs(vec![public]).unwrap(), vec![public]);
        assert!(validate_resolved_addrs(vec![public, private]).is_err());
    }

    #[test]
    fn catalog_json_matches_web_schema() {
        let raw = String::from_utf8(build_catalog_json_bytes()).expect("valid utf-8");
        assert!(raw.contains(r#""audio/data""#));
        assert!(raw.contains(r#""codec":"opus""#));
        assert!(raw.contains(r#""sampleRate":48000"#));
        assert!(raw.contains(r#""numberOfChannels":1"#));
        assert!(raw.contains(r#""bitrate":64000"#));
        assert!(raw.contains(r#""kind":"legacy""#));
    }

    #[test]
    fn connect_request_includes_moq_lite_alpns() {
        let url = url::Url::parse("https://moq.nostrnests.com:4443/nests/test").unwrap();
        let req = build_webtransport_connect_request(url);
        for alpn in moq_lite::ALPNS {
            assert!(
                req.protocols.iter().any(|p| p == alpn),
                "missing moq-lite ALPN {alpn}"
            );
        }
    }

    #[tokio::test]
    async fn separate_publish_and_subscribe_origins_do_not_echo() {
        let pub_origin = moq_lite::Origin::random().produce();
        let sub_origin = moq_lite::Origin::random().produce();
        let mut broadcast = moq_lite::Broadcast::new().produce();
        let _audio = broadcast
            .create_track(moq_lite::Track::new("audio/data"))
            .unwrap();
        let mut catalog = broadcast
            .create_track(moq_lite::Track::new("catalog.json"))
            .unwrap();
        let mut grp = catalog.append_group().unwrap();
        grp.write_frame(build_catalog_json_bytes()).unwrap();
        let _ = grp.finish();

        let my_pk = "aa".repeat(32);
        pub_origin.publish_broadcast(my_pk.as_str(), broadcast.consume());

        // Publish origin exposes the broadcast; subscribe origin stays clean (no local echo).
        assert!(pub_origin.consume().get_broadcast(my_pk.as_str()).is_some());
        assert!(sub_origin.consume().get_broadcast(my_pk.as_str()).is_none());
    }

    #[tokio::test]
    async fn pending_subscribe_does_not_block_engine_command_loop() {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (sub_complete_tx, sub_complete_rx) = mpsc::unbounded_channel();
        let sub_origin = moq_lite::Origin::random().produce();
        let is_muted = Arc::new(AtomicBool::new(true));
        let mut engine = Engine {
            cmd_rx,
            sub_complete_tx,
            sub_complete_rx,
            session_gen: 1,
            next_subscribe_id: 0,
            quic_endpoint: None,
            moq_session: None,
            pub_origin: None,
            sub_origin: Some(sub_origin),
            local_pubkey: Some("aa".repeat(32)),
            broadcast: None,
            catalog_track: None,
            track: None,
            capture_effects: CaptureAcousticEffects::default(),
            input_stream: None,
            selected_input_device: None,
            output_stream: None,
            mixer_channels: Arc::new(StdMutex::new(Vec::new())),
            announce_task: None,
            pending_subscribes: HashMap::new(),
            subscribers: HashMap::new(),
            is_muted: is_muted.clone(),
            encoding_shutdown: Arc::new(AtomicBool::new(false)),
            publishing_armed: false,
            mic_level: Arc::new(AtomicU32::new(0)),
            participant_levels: Arc::new(StdMutex::new(HashMap::new())),
            participant_volumes: Arc::new(StdMutex::new(HashMap::new())),
            master_volume: Arc::new(AtomicU32::new(1.0f32.to_bits())),
            is_deafened: Arc::new(AtomicBool::new(false)),
            announced_participants: Arc::new(StdMutex::new(HashSet::new())),
            last_frame_ms: Arc::new(StdMutex::new(HashMap::new())),
            jwt_refresh_tracker: JwtRefreshTracker::default(),
            cliff_detector: AudioCliffDetector::default(),
            jwt_refresh_due: Arc::new(AtomicBool::new(false)),
            reconnect_requested: Arc::new(AtomicBool::new(false)),
        };

        let local = tokio::task::LocalSet::new();
        local
            .run_until(async move {
                let engine_task = tokio::task::spawn_local(async move {
                    engine.run().await;
                });

                // Subscribe to an unannounced speaker (would previously block Engine for 5s).
                let (sub_tx, sub_rx) = oneshot::channel();
                cmd_tx
                    .send(NativeCmd::SubscribeToParticipant {
                        pubkey: "bb".repeat(32),
                        reply: sub_tx,
                    })
                    .unwrap();

                // A mute command sent right behind it must complete well under 500ms, NOT wait 5s.
                let (mute_tx, mute_rx) = oneshot::channel();
                cmd_tx
                    .send(NativeCmd::SetMuted {
                        muted: false,
                        reply: mute_tx,
                    })
                    .unwrap();
                let mute_res = tokio::time::timeout(std::time::Duration::from_millis(500), mute_rx)
                    .await
                    .expect("SetMuted must not be blocked by pending 5s subscribe wait")
                    .expect("SetMuted reply channel");
                assert!(mute_res.is_ok());
                assert!(!is_muted.load(Ordering::Relaxed));

                // Disconnect must also complete immediately and cancel the pending subscribe wait.
                let (disc_tx, disc_rx) = oneshot::channel();
                cmd_tx
                    .send(NativeCmd::Disconnect { reply: disc_tx })
                    .unwrap();
                let disc_res = tokio::time::timeout(std::time::Duration::from_millis(500), disc_rx)
                    .await
                    .expect("Disconnect must not be blocked by pending 5s subscribe wait")
                    .expect("Disconnect reply channel");
                assert!(disc_res.is_ok());

                // The aborted subscribe waiter drops or errors promptly instead of hanging 5s.
                let sub_outcome =
                    tokio::time::timeout(std::time::Duration::from_millis(500), sub_rx)
                        .await
                        .expect("cancelled subscribe must wake caller immediately");
                assert!(
                    sub_outcome.is_err() || sub_outcome.unwrap().is_err(),
                    "cancelled subscribe must not succeed"
                );

                drop(cmd_tx);
                let _ = engine_task.await;
            })
            .await;
    }

    #[test]
    fn jwt_refresh_tracker_fires_proactively_at_540s_for_600s_ttl() {
        assert_eq!(MOQ_JWT_TTL_SECS, 600);
        assert_eq!(MOQ_JWT_PROACTIVE_REFRESH_SECS, 540);
        let mut tracker = JwtRefreshTracker::default();
        let start_ms = 1_770_000_000_000.0;
        assert!(!tracker.poll_refresh_due(start_ms));

        tracker.on_connected(start_ms);
        assert!(!tracker.poll_refresh_due(start_ms + 539_999.0));
        assert!(tracker.poll_refresh_due(start_ms + 540_000.0));
        // Fires once per connection epoch until reconnected.
        assert!(!tracker.poll_refresh_due(start_ms + 560_000.0));

        tracker.on_connected(start_ms + 541_000.0);
        assert!(!tracker.poll_refresh_due(start_ms + 541_000.0 + 10_000.0));
        assert!(tracker.poll_refresh_due(start_ms + 541_000.0 + 540_000.0));
    }

    #[test]
    fn audio_cliff_detector_triggers_reconnect_after_3s_stalled_frames() {
        let mut detector = AudioCliffDetector::default();
        let mut subscribed = HashSet::new();
        subscribed.insert("aa".repeat(32));
        let mut last_frames = HashMap::new();
        let base_ms = 1_770_000_000_000.0;

        // No decoded frames yet: warming up, does not false-trigger.
        assert!(!detector.poll_stalled(true, &subscribed, &last_frames, base_ms + 5_000.0));

        last_frames.insert("aa".repeat(32), base_ms);
        // <= 3000ms is within tolerance.
        assert!(!detector.poll_stalled(true, &subscribed, &last_frames, base_ms + 3_000.0));
        // > 3000ms triggers reconnect once.
        assert!(detector.poll_stalled(true, &subscribed, &last_frames, base_ms + 3_001.0));
        assert!(!detector.poll_stalled(true, &subscribed, &last_frames, base_ms + 4_000.0));

        // Fresh decoded frame clears stall state so a later cliff can trigger again.
        last_frames.insert("aa".repeat(32), base_ms + 4_500.0);
        assert!(!detector.poll_stalled(true, &subscribed, &last_frames, base_ms + 5_000.0));
        assert!(detector.poll_stalled(true, &subscribed, &last_frames, base_ms + 7_501.0));
    }

    #[test]
    fn capture_acoustic_effects_release_strictly_before_audio_record_release() {
        let mut effects = CaptureAcousticEffects {
            attached: vec![
                AcousticEffectKind::Aec,
                AcousticEffectKind::Ns,
                AcousticEffectKind::Agc,
            ],
            released_before_capture: false,
        };
        let mut teardown_events: Vec<&'static str> = Vec::new();
        for kind in effects.release_before_capture_drop() {
            match kind {
                AcousticEffectKind::Agc => teardown_events.push("release_agc"),
                AcousticEffectKind::Ns => teardown_events.push("release_ns"),
                AcousticEffectKind::Aec => teardown_events.push("release_aec"),
            }
        }
        assert!(effects.released_before_capture);
        assert!(effects.attached.is_empty());
        teardown_events.push("release_audio_record");
        assert_eq!(
            teardown_events,
            vec!["release_agc", "release_ns", "release_aec", "release_audio_record"]
        );
    }

    #[test]
    fn pure_rust_opus_codec_round_trip_and_bounds_checks() {
        let mut encoder = opus_codec::Encoder::new(
            SAMPLE_RATE,
            opus_codec::Channels::Mono,
            opus_codec::Application::Audio,
        )
        .expect("create encoder");
        encoder.set_bitrate(AUDIO_BITRATE_BPS).expect("set bitrate");
        encoder.set_signal_voice().expect("set voice signal");

        // Reject invalid sample rates and empty slices cleanly.
        assert!(
            opus_codec::Encoder::new(
                44_100,
                opus_codec::Channels::Mono,
                opus_codec::Application::Audio,
            )
            .is_err()
        );
        assert!(opus_codec::Decoder::new(44_100, opus_codec::Channels::Mono).is_err());

        let pcm: Vec<f32> = (0..OPUS_FRAME_SIZE)
            .map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / SAMPLE_RATE as f32).sin() * 0.4)
            .collect();
        let mut packet = vec![0u8; 4000];
        assert!(encoder.encode_float(&[], &mut packet).is_err());
        assert!(encoder.encode_float(&pcm, &mut []).is_err());

        let encoded_len = encoder
            .encode_float(&pcm, &mut packet)
            .expect("encode 20ms frame");
        assert!(encoded_len > 0 && encoded_len <= packet.len());

        let mut decoder = opus_codec::Decoder::new(SAMPLE_RATE, opus_codec::Channels::Mono)
            .expect("create decoder");
        let mut decoded = vec![0.0f32; MAX_DECODE_SAMPLES];
        assert!(decoder.decode_float(&[], &mut decoded, false).is_err());
        assert!(decoder.decode_float(&packet[..encoded_len], &mut [], false).is_err());

        let decoded_len = decoder
            .decode_float(&packet[..encoded_len], &mut decoded, false)
            .expect("decode 20ms frame");
        assert_eq!(decoded_len, OPUS_FRAME_SIZE);
    }
}
