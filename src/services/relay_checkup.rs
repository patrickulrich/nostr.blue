//! Active 3-client Relay Health Checkup runner.
//!
//! Spins up three completely isolated temporary relay connections (never
//! touching the app's main relay pool) that strictly honor the active native
//! SOCKS5/Tor proxy configuration (`nostr_client::active_relay_options_with_proxy`),
//! `.reconnect(false)`, `CheckupAdmitPolicy` (target relay only), and guaranteed
//! `.shutdown()` teardown via RAII drop guards + explicit async shutdown:
//!
//! 1. **Authenticated user client**: uses the signed-in user's `BlueAuthenticator`
//!    (when signed in) with `SleepWhenIdle::Disabled` to keep the socket pinned
//!    across `writeThroughAuth`.
//! 2. **Anonymous client**: no authenticator (`admit_auth` rejected), used to
//!    audit unauthenticated read privacy and baseline connectivity.
//! 3. **Throwaway stranger client**: fresh `Keys::generate()` with
//!    `SignerAuthenticator::new(...)`, used to test stranger `kind:1059` inbox
//!    delivery (with empty `content = ""`) and third-party DM read isolation.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use futures::{FutureExt, StreamExt};
use nostr::event::{Event, EventBuilder, EventId, FinalizeEvent, FinalizeUnsignedEvent, Kind, Tag};
use nostr::filter::Filter;
use nostr::key::{Keys, PublicKey};
use nostr::message::{ClientMessage, RelayMessage, SubscriptionId};
use nostr::nips::nip11::RelayInformationDocument;
use nostr::types::url::RelayUrl;
use nostr::types::Timestamp;
use nostr_sdk::authenticator::SignerAuthenticator;
use nostr_sdk::error::Error as SdkError;
use nostr_sdk::policy::{AdmitPolicy, AdmitStatus};
use nostr_sdk::relay::{Relay, RelayCapabilities, RelayNotification, RelayStatus, SleepWhenIdle};
use universal_time::Instant;

use crate::services::admission_policy;
use crate::stores::relay::refusal;
use crate::stores::signer::BlueAuthenticator;
use crate::stores::{auth_store, nostr_client, relay};
use crate::utils::relay::{fetch_nip11_body, relay_http_url};

/// Default per-probe timeouts.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(6);
const WRITE_TIMEOUT: Duration = Duration::from_secs(6);
const READ_TIMEOUT: Duration = Duration::from_secs(4);
/// NIP-40 expiration window for temporary checkup probe events (seconds).
pub const CHECKUP_PROBE_TTL_SECS: u64 = 60;
/// Cap wire transcript entries to bound UI memory on chatty relays.
const MAX_TRANSCRIPT_ENTRIES: usize = 200;

/// Status of an individual checkup step or overall report summary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckupStepStatus {
    Pass,
    Warn,
    Fail,
    Skipped,
}

impl CheckupStepStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Pass => "Pass",
            Self::Warn => "Warn",
            Self::Fail => "Fail",
            Self::Skipped => "Skipped",
        }
    }
}

/// Direction of a wire transcript entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireDirection {
    Out,
    In,
    Info,
}

impl WireDirection {
    pub fn badge(self) -> &'static str {
        match self {
            Self::Out => "OUT",
            Self::In => "IN",
            Self::Info => "INFO",
        }
    }
}

/// Single protocol event recorded in the collapsible wire transcript.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WireTranscriptEntry {
    pub timestamp_ms: u64,
    pub client_label: String,
    pub direction: WireDirection,
    pub summary: String,
}

/// Result of one checkup probe step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckupStepResult {
    pub id: &'static str,
    pub title: String,
    pub status: CheckupStepStatus,
    pub detail: String,
    pub latency_ms: Option<u64>,
}

/// Rollup counts & overall health verdict for a [`RelayCheckupReport`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckupSummary {
    pub pass_count: usize,
    pub warn_count: usize,
    pub fail_count: usize,
    pub skipped_count: usize,
    pub overall: CheckupStepStatus,
}

/// Complete report returned by [`run_relay_checkup`] / [`run_relay_checkup_with_progress`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayCheckupReport {
    pub relay_url: String,
    pub checked_at_secs: u64,
    pub rtt_ms: Option<u64>,
    pub nip11_name: Option<String>,
    pub nip11_supported_nips: Vec<u16>,
    pub steps: Vec<CheckupStepResult>,
    pub transcript: Vec<WireTranscriptEntry>,
}

impl RelayCheckupReport {
    /// Summarize step statuses into counts and an overall health status.
    pub fn summary(&self) -> CheckupSummary {
        let mut pass_count = 0usize;
        let mut warn_count = 0usize;
        let mut fail_count = 0usize;
        let mut skipped_count = 0usize;
        for step in &self.steps {
            match step.status {
                CheckupStepStatus::Pass => pass_count += 1,
                CheckupStepStatus::Warn => warn_count += 1,
                CheckupStepStatus::Fail => fail_count += 1,
                CheckupStepStatus::Skipped => skipped_count += 1,
            }
        }
        let overall = if fail_count > 0 {
            CheckupStepStatus::Fail
        } else if warn_count > 0 {
            CheckupStepStatus::Warn
        } else if pass_count > 0 {
            CheckupStepStatus::Pass
        } else {
            CheckupStepStatus::Skipped
        };
        CheckupSummary {
            pass_count,
            warn_count,
            fail_count,
            skipped_count,
            overall,
        }
    }
}

/// Strict admission policy used by all 3 temporary Checkup clients:
/// allows ONLY the single target relay URL (rejecting any other URL), blocks
/// oversized frames, and toggles NIP-42 AUTH per client role (`allow_auth`).
#[derive(Debug, Clone)]
pub struct CheckupAdmitPolicy {
    target_key: String,
    allow_auth: bool,
}

impl CheckupAdmitPolicy {
    pub fn new(target_url: &RelayUrl, allow_auth: bool) -> Self {
        Self {
            target_key: admission_policy::relay_key(target_url.as_str()),
            allow_auth,
        }
    }

    fn matches_target(&self, relay_url: &RelayUrl) -> bool {
        !self.target_key.is_empty()
            && admission_policy::relay_key(relay_url.as_str()) == self.target_key
    }
}

impl AdmitPolicy for CheckupAdmitPolicy {
    fn admit_event<'a>(
        &'a self,
        _relay_url: &'a RelayUrl,
        _subscription_id: &'a SubscriptionId,
        event: &'a Event,
    ) -> Pin<Box<dyn Future<Output = Result<AdmitStatus, SdkError>> + Send + 'a>> {
        Box::pin(async move {
            let max_content = admission_policy::max_content_bytes_for_kind(event.kind);
            if event.content.len() > max_content {
                return Ok(AdmitStatus::rejected("Checkup: event content too large"));
            }
            let max_tags = admission_policy::max_tags_for_kind(event.kind);
            if event.tags.len() > max_tags {
                return Ok(AdmitStatus::rejected("Checkup: too many tags"));
            }
            Ok(AdmitStatus::success())
        })
    }

    fn admit_relay<'a>(
        &'a self,
        relay_url: &'a RelayUrl,
    ) -> Pin<Box<dyn Future<Output = Result<AdmitStatus, SdkError>> + Send + 'a>> {
        Box::pin(async move {
            if !self.matches_target(relay_url) {
                return Ok(AdmitStatus::rejected(
                    "Checkup client restricted to target relay",
                ));
            }
            if admission_policy::is_blocked_relay(relay_url) {
                return Ok(AdmitStatus::rejected("Relay is blocked"));
            }
            if !relay::coverage::is_connectable_relay_url(relay_url.as_str()) {
                return Ok(AdmitStatus::rejected("Relay URL is not connectable"));
            }
            Ok(AdmitStatus::success())
        })
    }

    fn admit_connection<'a>(
        &'a self,
        relay_url: &'a RelayUrl,
    ) -> Pin<Box<dyn Future<Output = Result<AdmitStatus, SdkError>> + Send + 'a>> {
        Box::pin(async move {
            if !self.matches_target(relay_url) {
                return Ok(AdmitStatus::rejected(
                    "Checkup connection restricted to target relay",
                ));
            }
            if admission_policy::is_blocked_relay(relay_url) {
                return Ok(AdmitStatus::rejected("Relay is blocked"));
            }
            Ok(AdmitStatus::success())
        })
    }

    fn admit_auth<'a>(
        &'a self,
        relay_url: &'a RelayUrl,
    ) -> Pin<Box<dyn Future<Output = Result<AdmitStatus, SdkError>> + Send + 'a>> {
        Box::pin(async move {
            if self.allow_auth && self.matches_target(relay_url) {
                Ok(AdmitStatus::success())
            } else {
                Ok(AdmitStatus::rejected(
                    "Checkup client configured without NIP-42 AUTH",
                ))
            }
        })
    }
}

/// RAII handle wrapping an isolated Checkup relay connection so even cancelled
/// futures (e.g. route navigation mid-checkup) immediately call `.shutdown()`.
struct IsolatedCheckupClient {
    relay: Relay,
    label: &'static str,
}

impl IsolatedCheckupClient {
    fn build(
        target_url: &RelayUrl,
        label: &'static str,
        allow_auth: bool,
        authenticator: Option<CheckupAuthKind>,
    ) -> Self {
        let opts = nostr_client::active_relay_options_with_proxy()
            .reconnect(false)
            .connect_timeout(CONNECT_TIMEOUT)
            .sleep_when_idle(SleepWhenIdle::Disabled)
            .limits(admission_policy::relay_limits());
        let mut builder = Relay::builder(target_url.clone())
            .admit_policy(CheckupAdmitPolicy::new(target_url, allow_auth))
            .capabilities(RelayCapabilities::READ | RelayCapabilities::WRITE)
            .opts(opts);
        match authenticator {
            Some(CheckupAuthKind::User(auth)) => {
                builder = builder.authenticator(auth);
            }
            Some(CheckupAuthKind::Stranger(keys)) => {
                builder = builder.authenticator(SignerAuthenticator::new(keys));
            }
            None => {}
        }
        Self {
            relay: builder.build(),
            label,
        }
    }

    async fn shutdown(self) {
        self.relay.shutdown();
    }
}

impl Drop for IsolatedCheckupClient {
    fn drop(&mut self) {
        self.relay.shutdown();
    }
}

enum CheckupAuthKind {
    User(BlueAuthenticator),
    Stranger(Keys),
}

/// Build an expiring NIP-40 `kind:1` write-probe event builder (`expiration = now + 60s`).
pub fn build_expiring_write_probe_builder(now_secs: u64) -> EventBuilder {
    let expiration = now_secs.saturating_add(CHECKUP_PROBE_TTL_SECS);
    EventBuilder::new(
        Kind::TextNote,
        "nostr.blue relay checkup probe (auto-expires in 60s)",
    )
    .tag(Tag::expiration(Timestamp::from(expiration)))
    .tag(Tag::hashtag("nostr-blue-checkup"))
}

/// Build a throwaway-stranger `kind:1059` DM inbox delivery probe.
///
/// Protocol safety invariant: MUST carry empty `content = ""` so no decoy
/// ciphertext or plaintext ever enters a user's inbox, tagged with `["p", recipient]`
/// and a 60-second NIP-40 `["expiration", ...]` tag.
pub fn build_stranger_gift_wrap_probe(
    stranger_keys: &Keys,
    recipient_pubkey: PublicKey,
    now_secs: u64,
) -> Result<Event, String> {
    let expiration = now_secs.saturating_add(CHECKUP_PROBE_TTL_SECS);
    EventBuilder::new(Kind::GiftWrap, "")
        .tag(Tag::public_key(recipient_pubkey))
        .tag(Tag::expiration(Timestamp::from(expiration)))
        .finalize(stranger_keys)
        .map_err(|e| format!("Failed to sign stranger gift-wrap probe: {e}"))
}

/// Build a NIP-09 `kind:5` deletion event builder cleaning up a temporary checkup probe.
pub fn build_nip09_cleanup_builder(
    target_event_id: EventId,
    target_kind: Kind,
    now_secs: u64,
) -> EventBuilder {
    let expiration = now_secs.saturating_add(CHECKUP_PROBE_TTL_SECS);
    EventBuilder::new(Kind::EventDeletion, "Relay health checkup cleanup")
        .tag(Tag::event(target_event_id))
        .tag(Tag::custom("k", vec![target_kind.as_u16().to_string()]))
        .tag(Tag::expiration(Timestamp::from(expiration)))
}

fn push_transcript(
    transcript: &mut Vec<WireTranscriptEntry>,
    client_label: &str,
    direction: WireDirection,
    summary: impl Into<String>,
) {
    if transcript.len() >= MAX_TRANSCRIPT_ENTRIES {
        return;
    }
    transcript.push(WireTranscriptEntry {
        timestamp_ms: crate::platform::timestamp::now_millis(),
        client_label: client_label.to_string(),
        direction,
        summary: summary.into(),
    });
}

fn short_hex(hex: &str) -> &str {
    hex.get(..10).unwrap_or(hex)
}

struct ReqProbeOutcome {
    events: Vec<Event>,
    closed_reason: Option<String>,
    timed_out: bool,
    authenticated: bool,
}

/// Issue a one-shot `REQ` on an isolated checkup relay, recording wire frames
/// into `transcript` and closing the subscription on every exit path.
async fn run_one_shot_req(
    client: &IsolatedCheckupClient,
    filter: Filter,
    filter_desc: &str,
    timeout: Duration,
    transcript: &mut Vec<WireTranscriptEntry>,
) -> ReqProbeOutcome {
    let sub_id = SubscriptionId::generate();
    let sub_short = short_hex(sub_id.as_str()).to_string();
    let mut notifications = client.relay.notifications();
    push_transcript(
        transcript,
        client.label,
        WireDirection::Out,
        format!("REQ {sub_short} {filter_desc}"),
    );

    if let Err(e) = client
        .relay
        .send_msg(ClientMessage::req(sub_id.clone(), vec![filter]))
        .await
    {
        push_transcript(
            transcript,
            client.label,
            WireDirection::Info,
            format!("REQ send failed: {e}"),
        );
        return ReqProbeOutcome {
            events: Vec::new(),
            closed_reason: Some(e.to_string()),
            timed_out: false,
            authenticated: false,
        };
    }

    let mut events = Vec::new();
    let mut closed_reason = None;
    let mut timed_out = false;
    let mut authenticated = false;
    let mut deadline = Box::pin(crate::platform::timer::sleep(timeout).fuse());

    loop {
        let next_notif = notifications.next().fuse();
        futures::pin_mut!(next_notif);
        let notif = futures::select! {
            item = next_notif => item,
            _ = deadline => {
                timed_out = true;
                push_transcript(
                    transcript,
                    client.label,
                    WireDirection::Info,
                    format!("REQ {sub_short} timed out after {}ms", timeout.as_millis()),
                );
                break;
            }
        };
        let Some(notif) = notif else {
            break;
        };
        match notif {
            RelayNotification::Authenticated => {
                authenticated = true;
                push_transcript(
                    transcript,
                    client.label,
                    WireDirection::In,
                    "NIP-42 AUTH accepted",
                );
            }
            RelayNotification::AuthenticationFailed => {
                push_transcript(
                    transcript,
                    client.label,
                    WireDirection::In,
                    "NIP-42 AUTH failed",
                );
            }
            RelayNotification::Message { message } => match message.as_ref() {
                RelayMessage::Event {
                    subscription_id,
                    event,
                } if subscription_id.as_ref() == &sub_id => {
                    push_transcript(
                        transcript,
                        client.label,
                        WireDirection::In,
                        format!(
                            "EVENT {} kind:{}",
                            short_hex(&event.id.to_hex()),
                            event.kind.as_u16()
                        ),
                    );
                    events.push((**event).clone());
                }
                RelayMessage::EndOfStoredEvents(id) if id.as_ref() == &sub_id => {
                    push_transcript(
                        transcript,
                        client.label,
                        WireDirection::In,
                        format!("EOSE {sub_short} ({} event(s))", events.len()),
                    );
                    break;
                }
                RelayMessage::Closed {
                    subscription_id,
                    message,
                } if subscription_id.as_ref() == &sub_id => {
                    push_transcript(
                        transcript,
                        client.label,
                        WireDirection::In,
                        format!("CLOSED {sub_short}: {message}"),
                    );
                    closed_reason = Some(message.to_string());
                    break;
                }
                RelayMessage::Auth { challenge } => {
                    push_transcript(
                        transcript,
                        client.label,
                        WireDirection::In,
                        format!("AUTH challenge ({} bytes)", challenge.len()),
                    );
                }
                RelayMessage::Notice(notice) => {
                    push_transcript(
                        transcript,
                        client.label,
                        WireDirection::In,
                        format!("NOTICE: {notice}"),
                    );
                }
                _ => {}
            },
            RelayNotification::RelayStatus { status }
                if matches!(
                    status,
                    RelayStatus::Disconnected
                        | RelayStatus::Terminated
                        | RelayStatus::Banned
                        | RelayStatus::Shutdown
                ) =>
            {
                push_transcript(
                    transcript,
                    client.label,
                    WireDirection::Info,
                    format!("Socket status changed: {status:?}"),
                );
                break;
            }
            _ => {}
        }
    }

    let _ = client.relay.send_msg(ClientMessage::close(sub_id)).await;
    ReqProbeOutcome {
        events,
        closed_reason,
        timed_out,
        authenticated,
    }
}

/// Extract raw NIP-11 `limitation.max_limit` and `limitation.max_filters` so
/// Checkup feeds discovered limits back into `refusal::record_nip11_limits`.
fn extract_raw_nip11_limits(body: &str) -> (Option<usize>, Option<usize>) {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(body) else {
        return (None, None);
    };
    let lim = val.get("limitation");
    let max_limit = lim
        .and_then(|l| l.get("max_limit"))
        .and_then(|v| v.as_u64())
        .and_then(|v| usize::try_from(v).ok())
        .filter(|&v| v > 0);
    let max_filters = lim
        .and_then(|l| l.get("max_filters"))
        .and_then(|v| v.as_u64())
        .and_then(|v| usize::try_from(v).ok())
        .filter(|&v| v > 0);
    (max_limit, max_filters)
}

/// Run the full 3-client Active Relay Health Checkup against `relay_url`.
#[allow(dead_code)]
pub async fn run_relay_checkup(relay_url: &str) -> RelayCheckupReport {
    run_relay_checkup_with_progress(relay_url, |_, _| {}).await
}

/// Run the full 3-client Active Relay Health Checkup against `relay_url`,
/// invoking `on_progress(current_stage_label, completed_steps)` after each probe
/// so the UI can render live progress.
pub async fn run_relay_checkup_with_progress<F>(
    relay_url: &str,
    mut on_progress: F,
) -> RelayCheckupReport
where
    F: FnMut(&str, &[CheckupStepResult]),
{
    let checked_at_secs = crate::platform::timestamp::now_secs();
    let mut steps: Vec<CheckupStepResult> = Vec::with_capacity(7);
    let mut transcript: Vec<WireTranscriptEntry> = Vec::new();
    let mut rtt_ms: Option<u64> = None;
    let mut nip11_name: Option<String> = None;
    let mut nip11_supported_nips: Vec<u16> = Vec::new();

    let target_url = match RelayUrl::parse(relay_url.trim()) {
        Ok(u) => u,
        Err(e) => {
            steps.push(CheckupStepResult {
                id: "connect",
                title: "WebSocket Connect".to_string(),
                status: CheckupStepStatus::Fail,
                detail: format!("Invalid relay URL: {e}"),
                latency_ms: None,
            });
            return RelayCheckupReport {
                relay_url: relay_url.to_string(),
                checked_at_secs,
                rtt_ms: None,
                nip11_name: None,
                nip11_supported_nips,
                steps,
                transcript,
            };
        }
    };

    if relay::is_relay_blocked(target_url.as_str())
        || admission_policy::is_blocked_relay(&target_url)
    {
        steps.push(CheckupStepResult {
            id: "connect",
            title: "WebSocket Connect".to_string(),
            status: CheckupStepStatus::Fail,
            detail: "Relay is on your blocked list; checkup aborted".to_string(),
            latency_ms: None,
        });
        return RelayCheckupReport {
            relay_url: target_url.to_string(),
            checked_at_secs,
            rtt_ms: None,
            nip11_name: None,
            nip11_supported_nips,
            steps,
            transcript,
        };
    }

    if !relay::coverage::is_connectable_relay_url(target_url.as_str()) {
        steps.push(CheckupStepResult {
            id: "connect",
            title: "WebSocket Connect".to_string(),
            status: CheckupStepStatus::Fail,
            detail: "Relay URL is not connectable under current network/proxy policy".to_string(),
            latency_ms: None,
        });
        return RelayCheckupReport {
            relay_url: target_url.to_string(),
            checked_at_secs,
            rtt_ms: None,
            nip11_name: None,
            nip11_supported_nips,
            steps,
            transcript,
        };
    }

    // Prepare the 3 isolated temporary clients before running probes.
    let active_signer = nostr_client::get_signer();
    let user_pubkey = auth_store::get_pubkey().and_then(|hex| PublicKey::from_hex(&hex).ok());
    let user_client = active_signer.as_ref().map(|signer| {
        let auth = BlueAuthenticator::new(signer.as_nostr_signer(), user_pubkey);
        IsolatedCheckupClient::build(&target_url, "user", true, Some(CheckupAuthKind::User(auth)))
    });
    let anon_client = IsolatedCheckupClient::build(&target_url, "anon", false, None);
    let stranger_keys = Keys::generate();
    let stranger_client = IsolatedCheckupClient::build(
        &target_url,
        "stranger",
        true,
        Some(CheckupAuthKind::Stranger(stranger_keys.clone())),
    );

    // ── Probe 1: Live WebSocket Connect + RTT ──
    on_progress("Connecting WebSocket...", &steps);
    let connect_start = Instant::now();
    push_transcript(
        &mut transcript,
        "anon",
        WireDirection::Out,
        format!("WebSocket connect -> {target_url}"),
    );
    let anon_connected = match anon_client.relay.try_connect().timeout(CONNECT_TIMEOUT).await {
        Ok(()) => {
            let ms = connect_start.elapsed().as_millis() as u64;
            rtt_ms = Some(ms);
            push_transcript(
                &mut transcript,
                "anon",
                WireDirection::In,
                format!("Connected in {ms}ms"),
            );
            true
        }
        Err(e) => {
            push_transcript(
                &mut transcript,
                "anon",
                WireDirection::Info,
                format!("Connect failed: {e}"),
            );
            steps.push(CheckupStepResult {
                id: "connect",
                title: "WebSocket Connect".to_string(),
                status: CheckupStepStatus::Fail,
                detail: format!("Failed to establish WebSocket connection: {e}"),
                latency_ms: Some(connect_start.elapsed().as_millis() as u64),
            });
            false
        }
    };

    let mut user_connected = false;
    let mut stranger_connected = false;
    if anon_connected {
        let ms = rtt_ms.unwrap_or(0);
        steps.push(CheckupStepResult {
            id: "connect",
            title: "WebSocket Connect".to_string(),
            status: if ms > 2_500 {
                CheckupStepStatus::Warn
            } else {
                CheckupStepStatus::Pass
            },
            detail: format!("Live WebSocket handshake succeeded ({ms}ms RTT)"),
            latency_ms: Some(ms),
        });

        if let Some(ref uc) = user_client {
            push_transcript(
                &mut transcript,
                "user",
                WireDirection::Out,
                format!("WebSocket connect (authenticated) -> {target_url}"),
            );
            match uc.relay.try_connect().timeout(CONNECT_TIMEOUT).await {
                Ok(()) => {
                    user_connected = true;
                    push_transcript(
                        &mut transcript,
                        "user",
                        WireDirection::In,
                        "Authenticated client connected",
                    );
                }
                Err(e) => {
                    push_transcript(
                        &mut transcript,
                        "user",
                        WireDirection::Info,
                        format!("Authenticated client connect failed: {e}"),
                    );
                }
            }
        }

        push_transcript(
            &mut transcript,
            "stranger",
            WireDirection::Out,
            format!("WebSocket connect (throwaway key) -> {target_url}"),
        );
        match stranger_client
            .relay
            .try_connect()
            .timeout(CONNECT_TIMEOUT)
            .await
        {
            Ok(()) => {
                stranger_connected = true;
                push_transcript(
                    &mut transcript,
                    "stranger",
                    WireDirection::In,
                    "Throwaway stranger client connected",
                );
            }
            Err(e) => {
                push_transcript(
                    &mut transcript,
                    "stranger",
                    WireDirection::Info,
                    format!("Stranger client connect failed: {e}"),
                );
            }
        }
    }

    // ── Probe 2: NIP-11 Metadata & Limits ──
    on_progress("Fetching NIP-11 metadata...", &steps);
    let nip11_start = Instant::now();
    match relay_http_url(target_url.as_str()) {
        Ok(http_url) => {
            push_transcript(
                &mut transcript,
                "http",
                WireDirection::Out,
                format!("GET {http_url} (Accept: application/nostr+json)"),
            );
            match fetch_nip11_body(&http_url).await {
                Ok(body) => {
                    let elapsed = nip11_start.elapsed().as_millis() as u64;
                    let (raw_max_limit, raw_max_filters) = extract_raw_nip11_limits(&body);
                    refusal::record_nip11_limits(&target_url, raw_max_limit, raw_max_filters);
                    match RelayInformationDocument::from_json(&body) {
                        Ok(doc) => {
                            nip11_name = doc.name.clone().filter(|s| !s.trim().is_empty());
                            nip11_supported_nips = doc.supported_nips.clone().unwrap_or_default();
                            let lim = doc.limitation.as_ref();
                            let auth_req = lim.and_then(|l| l.auth_required).unwrap_or(false);
                            let paid = lim.and_then(|l| l.payment_required).unwrap_or(false);
                            let max_lim_desc = raw_max_limit
                                .map(|n| format!("max_limit={n}"))
                                .unwrap_or_else(|| "max_limit=unset".to_string());
                            let max_flt_desc = raw_max_filters
                                .map(|n| format!(", max_filters={n}"))
                                .unwrap_or_default();
                            push_transcript(
                                &mut transcript,
                                "http",
                                WireDirection::In,
                                format!(
                                    "200 OK ({} bytes, {} NIPs, {max_lim_desc}{max_flt_desc})",
                                    body.len(),
                                    nip11_supported_nips.len()
                                ),
                            );
                            steps.push(CheckupStepResult {
                                id: "nip11",
                                title: "NIP-11 Metadata & Limits".to_string(),
                                status: CheckupStepStatus::Pass,
                                detail: format!(
                                    "{} · {} NIPs · auth_required={auth_req}, paid={paid}, {max_lim_desc}{max_flt_desc}",
                                    nip11_name.as_deref().unwrap_or("Unnamed relay"),
                                    nip11_supported_nips.len()
                                ),
                                latency_ms: Some(elapsed),
                            });
                        }
                        Err(e) => {
                            push_transcript(
                                &mut transcript,
                                "http",
                                WireDirection::In,
                                format!("200 OK but malformed NIP-11 JSON: {e}"),
                            );
                            steps.push(CheckupStepResult {
                                id: "nip11",
                                title: "NIP-11 Metadata & Limits".to_string(),
                                status: CheckupStepStatus::Warn,
                                detail: format!("NIP-11 JSON non-standard: {e}"),
                                latency_ms: Some(elapsed),
                            });
                        }
                    }
                }
                Err(e) => {
                    let elapsed = nip11_start.elapsed().as_millis() as u64;
                    push_transcript(
                        &mut transcript,
                        "http",
                        WireDirection::Info,
                        format!("NIP-11 fetch error: {e}"),
                    );
                    steps.push(CheckupStepResult {
                        id: "nip11",
                        title: "NIP-11 Metadata & Limits".to_string(),
                        status: CheckupStepStatus::Warn,
                        detail: format!("NIP-11 document unreachable (or missing CORS on web): {e}"),
                        latency_ms: Some(elapsed),
                    });
                }
            }
        }
        Err(e) => {
            steps.push(CheckupStepResult {
                id: "nip11",
                title: "NIP-11 Metadata & Limits".to_string(),
                status: CheckupStepStatus::Warn,
                detail: format!("NIP-11 HTTP conversion skipped: {e}"),
                latency_ms: None,
            });
        }
    }

    if !anon_connected {
        for (id, title) in [
            ("write_readback", "NIP-40 Write & Readback"),
            ("stranger_inbox", "Stranger DM Inbox Delivery"),
            ("dm_privacy", "DM Read-Privacy Audit"),
            ("nip50_search", "NIP-50 Search Probe"),
            ("nip09_cleanup", "NIP-09 Probe Cleanup"),
        ] {
            steps.push(CheckupStepResult {
                id,
                title: title.to_string(),
                status: CheckupStepStatus::Skipped,
                detail: "Skipped because WebSocket connection failed".to_string(),
                latency_ms: None,
            });
        }
        if let Some(uc) = user_client {
            uc.shutdown().await;
        }
        anon_client.shutdown().await;
        stranger_client.shutdown().await;
        return RelayCheckupReport {
            relay_url: target_url.to_string(),
            checked_at_secs,
            rtt_ms,
            nip11_name,
            nip11_supported_nips,
            steps,
            transcript,
        };
    }

    // ── Probe 3: Expiring NIP-40 Write Probe (pinning socket across writeThroughAuth) + Readback ──
    on_progress("Running NIP-40 write & readback probe...", &steps);
    let mut published_probe_id: Option<EventId> = None;
    match (&user_client, &active_signer, user_pubkey) {
        (Some(uc), Some(signer), Some(pk)) if user_connected => {
            let write_start = Instant::now();
            let now = crate::platform::timestamp::now_secs();
            let unsigned = build_expiring_write_probe_builder(now).finalize_unsigned(pk);
            match signer.as_nostr_signer().sign_event(unsigned).await {
                Ok(probe_event) => {
                    let probe_id = probe_event.id;
                    let short_id = short_hex(&probe_id.to_hex()).to_string();
                    push_transcript(
                        &mut transcript,
                        "user",
                        WireDirection::Out,
                        format!("EVENT {short_id} (kind:1, NIP-40 +{CHECKUP_PROBE_TTL_SECS}s)"),
                    );
                    match uc
                        .relay
                        .send_event(&probe_event)
                        .ok_timeout(WRITE_TIMEOUT)
                        .authentication_timeout(WRITE_TIMEOUT)
                        .await
                    {
                        Ok(out) => {
                            let ok_msg = out.status().message().unwrap_or("");
                            push_transcript(
                                &mut transcript,
                                "user",
                                WireDirection::In,
                                format!("OK {short_id} true {ok_msg}"),
                            );
                            published_probe_id = Some(probe_id);

                            // Verify readback on the same pinned authenticated socket.
                            let readback = run_one_shot_req(
                                uc,
                                Filter::new().id(probe_id).limit(1),
                                &format!("{{\"ids\":[\"{short_id}..\"],\"limit\":1}}"),
                                READ_TIMEOUT,
                                &mut transcript,
                            )
                            .await;
                            let elapsed = write_start.elapsed().as_millis() as u64;
                            if readback.events.iter().any(|ev| ev.id == probe_id) {
                                steps.push(CheckupStepResult {
                                    id: "write_readback",
                                    title: "NIP-40 Write & Readback".to_string(),
                                    status: CheckupStepStatus::Pass,
                                    detail: format!(
                                        "Write accepted & readback verified ({elapsed}ms, expires in {CHECKUP_PROBE_TTL_SECS}s)"
                                    ),
                                    latency_ms: Some(elapsed),
                                });
                            } else {
                                let suffix = readback
                                    .closed_reason
                                    .map(|r| format!(" (CLOSED: {r})"))
                                    .unwrap_or_default();
                                steps.push(CheckupStepResult {
                                    id: "write_readback",
                                    title: "NIP-40 Write & Readback".to_string(),
                                    status: CheckupStepStatus::Warn,
                                    detail: format!(
                                        "Write accepted (OK true), but readback returned 0 events{suffix}"
                                    ),
                                    latency_ms: Some(elapsed),
                                });
                            }
                        }
                        Err(e) => {
                            let elapsed = write_start.elapsed().as_millis() as u64;
                            let err_str = e.to_string();
                            push_transcript(
                                &mut transcript,
                                "user",
                                WireDirection::In,
                                format!("OK {short_id} false: {err_str}"),
                            );
                            let lower = err_str.to_ascii_lowercase();
                            let status = if lower.contains("restricted")
                                || lower.contains("payment")
                                || lower.contains("pow:")
                                || lower.contains("auth-required")
                            {
                                CheckupStepStatus::Warn
                            } else {
                                CheckupStepStatus::Fail
                            };
                            steps.push(CheckupStepResult {
                                id: "write_readback",
                                title: "NIP-40 Write & Readback".to_string(),
                                status,
                                detail: format!("Write rejected by relay: {err_str}"),
                                latency_ms: Some(elapsed),
                            });
                        }
                    }
                }
                Err(e) => {
                    steps.push(CheckupStepResult {
                        id: "write_readback",
                        title: "NIP-40 Write & Readback".to_string(),
                        status: CheckupStepStatus::Warn,
                        detail: format!("Could not sign write probe: {e}"),
                        latency_ms: None,
                    });
                }
            }
        }
        (Some(_), Some(_), Some(_)) => {
            steps.push(CheckupStepResult {
                id: "write_readback",
                title: "NIP-40 Write & Readback".to_string(),
                status: CheckupStepStatus::Fail,
                detail: "Authenticated user client failed to connect".to_string(),
                latency_ms: None,
            });
        }
        _ => {
            steps.push(CheckupStepResult {
                id: "write_readback",
                title: "NIP-40 Write & Readback".to_string(),
                status: CheckupStepStatus::Skipped,
                detail: "Sign in to run authenticated write & readback probe".to_string(),
                latency_ms: None,
            });
        }
    }

    // ── Probe 4: Stranger Inbox Delivery (kind:1059 with empty content = "") ──
    on_progress("Testing stranger DM inbox delivery...", &steps);
    let dm_recipient = user_pubkey.unwrap_or_else(|| Keys::generate().public_key());
    let mut stranger_dm_id: Option<EventId> = None;
    if stranger_connected {
        let dm_start = Instant::now();
        let now = crate::platform::timestamp::now_secs();
        match build_stranger_gift_wrap_probe(&stranger_keys, dm_recipient, now) {
            Ok(dm_event) => {
                let dm_id = dm_event.id;
                let short_id = short_hex(&dm_id.to_hex()).to_string();
                push_transcript(
                    &mut transcript,
                    "stranger",
                    WireDirection::Out,
                    format!("EVENT {short_id} (kind:1059, empty content, NIP-40 +{CHECKUP_PROBE_TTL_SECS}s)"),
                );
                match stranger_client
                    .relay
                    .send_event(&dm_event)
                    .ok_timeout(WRITE_TIMEOUT)
                    .authentication_timeout(WRITE_TIMEOUT)
                    .await
                {
                    Ok(out) => {
                        let elapsed = dm_start.elapsed().as_millis() as u64;
                        let msg = out.status().message().unwrap_or("");
                        push_transcript(
                            &mut transcript,
                            "stranger",
                            WireDirection::In,
                            format!("OK {short_id} true {msg}"),
                        );
                        stranger_dm_id = Some(dm_id);
                        steps.push(CheckupStepResult {
                            id: "stranger_inbox",
                            title: "Stranger DM Inbox Delivery".to_string(),
                            status: CheckupStepStatus::Pass,
                            detail: format!(
                                "Accepted throwaway stranger kind:1059 delivery ({elapsed}ms)"
                            ),
                            latency_ms: Some(elapsed),
                        });
                    }
                    Err(e) => {
                        let elapsed = dm_start.elapsed().as_millis() as u64;
                        let err_str = e.to_string();
                        push_transcript(
                            &mut transcript,
                            "stranger",
                            WireDirection::In,
                            format!("OK {short_id} false: {err_str}"),
                        );
                        steps.push(CheckupStepResult {
                            id: "stranger_inbox",
                            title: "Stranger DM Inbox Delivery".to_string(),
                            status: CheckupStepStatus::Warn,
                            detail: format!(
                                "Relay rejected stranger kind:1059 delivery (not suitable as open NIP-17 inbox): {err_str}"
                            ),
                            latency_ms: Some(elapsed),
                        });
                    }
                }
            }
            Err(e) => {
                steps.push(CheckupStepResult {
                    id: "stranger_inbox",
                    title: "Stranger DM Inbox Delivery".to_string(),
                    status: CheckupStepStatus::Fail,
                    detail: e,
                    latency_ms: None,
                });
            }
        }
    } else {
        steps.push(CheckupStepResult {
            id: "stranger_inbox",
            title: "Stranger DM Inbox Delivery".to_string(),
            status: CheckupStepStatus::Skipped,
            detail: "Throwaway stranger client could not connect".to_string(),
            latency_ms: None,
        });
    }

    // ── Probe 5: Private / DM Read-Privacy Audit ──
    on_progress("Auditing kind:1059 read privacy...", &steps);
    let privacy_start = Instant::now();
    let dm_filter = match stranger_dm_id {
        Some(id) => Filter::new()
            .kind(Kind::GiftWrap)
            .pubkey(dm_recipient)
            .id(id)
            .limit(5),
        None => Filter::new()
            .kind(Kind::GiftWrap)
            .pubkey(dm_recipient)
            .limit(5),
    };
    let anon_dm_probe = run_one_shot_req(
        &anon_client,
        dm_filter.clone(),
        "{\"kinds\":[1059],\"#p\":[<recipient>],\"limit\":5}",
        READ_TIMEOUT,
        &mut transcript,
    )
    .await;
    let anon_blocked_by_auth = anon_dm_probe.closed_reason.as_deref().is_some_and(|r| {
        let low = r.to_ascii_lowercase();
        low.contains("auth-required") || low.contains("restricted") || low.contains("blocked")
    });
    if !anon_dm_probe.events.is_empty() {
        let elapsed = privacy_start.elapsed().as_millis() as u64;
        steps.push(CheckupStepResult {
            id: "dm_privacy",
            title: "DM Read-Privacy Audit".to_string(),
            status: CheckupStepStatus::Warn,
            detail: format!(
                "Anonymous client read {} kind:1059 event(s) without NIP-42 AUTH — relay exposes gift wraps publicly",
                anon_dm_probe.events.len()
            ),
            latency_ms: Some(elapsed),
        });
    } else if anon_blocked_by_auth {
        let elapsed = privacy_start.elapsed().as_millis() as u64;
        let reason = anon_dm_probe.closed_reason.as_deref().unwrap_or("");
        steps.push(CheckupStepResult {
            id: "dm_privacy",
            title: "DM Read-Privacy Audit".to_string(),
            status: CheckupStepStatus::Pass,
            detail: format!("Anonymous kind:1059 read blocked ({reason})"),
            latency_ms: Some(elapsed),
        });
    } else if stranger_connected && stranger_dm_id.is_some() {
        // Also verify a third-party authenticated pubkey cannot read dm_recipient's kind:1059.
        let third_party_probe = run_one_shot_req(
            &stranger_client,
            dm_filter,
            "{\"kinds\":[1059],\"#p\":[<recipient>],\"limit\":5}",
            READ_TIMEOUT,
            &mut transcript,
        )
        .await;
        let elapsed = privacy_start.elapsed().as_millis() as u64;
        if !third_party_probe.events.is_empty() {
            steps.push(CheckupStepResult {
                id: "dm_privacy",
                title: "DM Read-Privacy Audit".to_string(),
                status: CheckupStepStatus::Warn,
                detail: format!(
                    "Anonymous read returned 0 events, but third-party authenticated key read {} recipient kind:1059 event(s)",
                    third_party_probe.events.len()
                ),
                latency_ms: Some(elapsed),
            });
        } else {
            let auth_note = if third_party_probe.authenticated {
                " (NIP-42 verified)"
            } else {
                ""
            };
            steps.push(CheckupStepResult {
                id: "dm_privacy",
                title: "DM Read-Privacy Audit".to_string(),
                status: CheckupStepStatus::Pass,
                detail: format!(
                    "Neither anonymous nor third-party authenticated client could read recipient kind:1059 probe{auth_note}"
                ),
                latency_ms: Some(elapsed),
            });
        }
    } else {
        let elapsed = privacy_start.elapsed().as_millis() as u64;
        steps.push(CheckupStepResult {
            id: "dm_privacy",
            title: "DM Read-Privacy Audit".to_string(),
            status: CheckupStepStatus::Pass,
            detail: "Anonymous kind:1059 query returned 0 events".to_string(),
            latency_ms: Some(elapsed),
        });
    }

    // ── Probe 6: NIP-50 Search Probe ──
    on_progress("Probing NIP-50 search capability...", &steps);
    let search_start = Instant::now();
    let advertises_nip50 = nip11_supported_nips.contains(&50);
    let search_filter = Filter::new().kind(Kind::TextNote).search("nostr").limit(1);
    let mut search_probe = run_one_shot_req(
        &anon_client,
        search_filter.clone(),
        "{\"kinds\":[1],\"search\":\"nostr\",\"limit\":1}",
        READ_TIMEOUT,
        &mut transcript,
    )
    .await;
    if search_probe
        .closed_reason
        .as_deref()
        .is_some_and(refusal::is_auth_required_refusal)
        && let Some(ref uc) = user_client
        && user_connected
    {
        search_probe = run_one_shot_req(
            uc,
            search_filter,
            "{\"kinds\":[1],\"search\":\"nostr\",\"limit\":1}",
            READ_TIMEOUT,
            &mut transcript,
        )
        .await;
    }
    let search_ms = search_start.elapsed().as_millis() as u64;
    if !search_probe.events.is_empty() {
        steps.push(CheckupStepResult {
            id: "nip50_search",
            title: "NIP-50 Search Probe".to_string(),
            status: CheckupStepStatus::Pass,
            detail: format!(
                "NIP-50 search returned {} matching note(s) ({search_ms}ms)",
                search_probe.events.len()
            ),
            latency_ms: Some(search_ms),
        });
    } else if let Some(reason) = search_probe.closed_reason {
        steps.push(CheckupStepResult {
            id: "nip50_search",
            title: "NIP-50 Search Probe".to_string(),
            status: if advertises_nip50 {
                CheckupStepStatus::Fail
            } else {
                CheckupStepStatus::Skipped
            },
            detail: if advertises_nip50 {
                format!("Advertises NIP-50 in NIP-11 but closed search REQ: {reason}")
            } else {
                format!("NIP-50 search not supported ({reason})")
            },
            latency_ms: Some(search_ms),
        });
    } else if search_probe.timed_out {
        steps.push(CheckupStepResult {
            id: "nip50_search",
            title: "NIP-50 Search Probe".to_string(),
            status: CheckupStepStatus::Warn,
            detail: format!("NIP-50 search timed out after {search_ms}ms"),
            latency_ms: Some(search_ms),
        });
    } else {
        steps.push(CheckupStepResult {
            id: "nip50_search",
            title: "NIP-50 Search Probe".to_string(),
            status: if advertises_nip50 {
                CheckupStepStatus::Pass
            } else {
                CheckupStepStatus::Warn
            },
            detail: if advertises_nip50 {
                format!("NIP-50 search accepted (EOSE with 0 matches in {search_ms}ms)")
            } else {
                format!(
                    "Relay answered EOSE with 0 hits (NIP-50 not advertised in NIP-11; {search_ms}ms)"
                )
            },
            latency_ms: Some(search_ms),
        });
    }

    // ── Probe 7: NIP-09 Cleanup of Temporary Probe Events ──
    on_progress("Cleaning up probe events (NIP-09)...", &steps);
    if let (Some(probe_id), Some(uc), Some(signer), Some(pk)) = (
        published_probe_id,
        &user_client,
        &active_signer,
        user_pubkey,
    ) {
        let cleanup_start = Instant::now();
        let now = crate::platform::timestamp::now_secs();
        let unsigned_del = build_nip09_cleanup_builder(probe_id, Kind::TextNote, now)
            .finalize_unsigned(pk);
        match signer.as_nostr_signer().sign_event(unsigned_del).await {
            Ok(del_event) => {
                let short_del = short_hex(&del_event.id.to_hex()).to_string();
                push_transcript(
                    &mut transcript,
                    "user",
                    WireDirection::Out,
                    format!(
                        "EVENT {short_del} (kind:5 NIP-09 delete for {})",
                        short_hex(&probe_id.to_hex())
                    ),
                );
                match uc
                    .relay
                    .send_event(&del_event)
                    .ok_timeout(WRITE_TIMEOUT)
                    .authentication_timeout(WRITE_TIMEOUT)
                    .await
                {
                    Ok(out) => {
                        let elapsed = cleanup_start.elapsed().as_millis() as u64;
                        let msg = out.status().message().unwrap_or("");
                        push_transcript(
                            &mut transcript,
                            "user",
                            WireDirection::In,
                            format!("OK {short_del} true {msg}"),
                        );
                        steps.push(CheckupStepResult {
                            id: "nip09_cleanup",
                            title: "NIP-09 Probe Cleanup".to_string(),
                            status: CheckupStepStatus::Pass,
                            detail: format!("NIP-09 deletion accepted ({elapsed}ms)"),
                            latency_ms: Some(elapsed),
                        });
                    }
                    Err(e) => {
                        let elapsed = cleanup_start.elapsed().as_millis() as u64;
                        push_transcript(
                            &mut transcript,
                            "user",
                            WireDirection::In,
                            format!("OK {short_del} false: {e}"),
                        );
                        steps.push(CheckupStepResult {
                            id: "nip09_cleanup",
                            title: "NIP-09 Probe Cleanup".to_string(),
                            status: CheckupStepStatus::Warn,
                            detail: format!(
                                "NIP-09 deletion rejected (probe still auto-expires via NIP-40 in {CHECKUP_PROBE_TTL_SECS}s): {e}"
                            ),
                            latency_ms: Some(elapsed),
                        });
                    }
                }
            }
            Err(e) => {
                steps.push(CheckupStepResult {
                    id: "nip09_cleanup",
                    title: "NIP-09 Probe Cleanup".to_string(),
                    status: CheckupStepStatus::Warn,
                    detail: format!(
                        "Could not sign NIP-09 cleanup (probe still auto-expires via NIP-40): {e}"
                    ),
                    latency_ms: None,
                });
            }
        }
    } else {
        steps.push(CheckupStepResult {
            id: "nip09_cleanup",
            title: "NIP-09 Probe Cleanup".to_string(),
            status: CheckupStepStatus::Skipped,
            detail: "No user write probe event published to delete".to_string(),
            latency_ms: None,
        });
    }

    // Best-effort NIP-09 deletion of the throwaway stranger kind:1059 probe.
    if let Some(dm_id) = stranger_dm_id
        && stranger_connected
    {
        let now = crate::platform::timestamp::now_secs();
        if let Ok(del_dm) = build_nip09_cleanup_builder(dm_id, Kind::GiftWrap, now)
            .finalize(&stranger_keys)
        {
            push_transcript(
                &mut transcript,
                "stranger",
                WireDirection::Out,
                format!(
                    "EVENT {} (kind:5 NIP-09 cleanup for stranger 1059)",
                    short_hex(&del_dm.id.to_hex())
                ),
            );
            let _ = stranger_client
                .relay
                .send_event(&del_dm)
                .ok_timeout(Duration::from_secs(3))
                .await;
        }
    }

    // Explicit deterministic shutdown of all 3 isolated clients.
    on_progress("Shutting down checkup clients...", &steps);
    if let Some(uc) = user_client {
        uc.shutdown().await;
    }
    anon_client.shutdown().await;
    stranger_client.shutdown().await;

    RelayCheckupReport {
        relay_url: target_url.to_string(),
        checked_at_secs,
        rtt_ms,
        nip11_name,
        nip11_supported_nips,
        steps,
        transcript,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiring_write_probe_sets_nip40_expiration_60s_ahead() {
        let keys = Keys::generate();
        let now = 1_750_000_000u64;
        let event = build_expiring_write_probe_builder(now)
            .finalize(&keys)
            .expect("sign probe");
        assert_eq!(event.kind, Kind::TextNote);
        assert_eq!(
            event.tags.expiration().map(|ts| ts.as_secs()),
            Some(now + CHECKUP_PROBE_TTL_SECS)
        );
        assert!(event.verify().is_ok());
    }

    #[test]
    fn stranger_gift_wrap_probe_has_empty_content_and_nip40_expiration() {
        let stranger = Keys::generate();
        let recipient = Keys::generate().public_key();
        let now = 1_750_000_500u64;
        let event =
            build_stranger_gift_wrap_probe(&stranger, recipient, now).expect("sign 1059 probe");
        assert_eq!(event.kind, Kind::GiftWrap);
        assert_eq!(
            event.content, "",
            "stranger kind:1059 DM probe MUST use empty content"
        );
        assert_eq!(event.pubkey, stranger.public_key());
        assert_eq!(
            event.tags.expiration().map(|ts| ts.as_secs()),
            Some(now + CHECKUP_PROBE_TTL_SECS)
        );
        assert!(
            event.tags.public_keys().any(|pk| pk == recipient),
            "stranger 1059 probe must tag recipient pubkey"
        );
        assert!(event.verify().is_ok());
    }

    #[test]
    fn nip09_cleanup_builder_targets_probe_event_and_kind() {
        let keys = Keys::generate();
        let now = 1_750_001_000u64;
        let probe = build_expiring_write_probe_builder(now)
            .finalize(&keys)
            .expect("sign probe");
        let cleanup = build_nip09_cleanup_builder(probe.id, Kind::TextNote, now)
            .finalize(&keys)
            .expect("sign cleanup");
        assert_eq!(cleanup.kind, Kind::EventDeletion);
        assert!(cleanup.tags.event_ids().any(|id| id == probe.id));
        assert!(cleanup.tags.iter().any(|t| {
            let s = t.as_slice();
            s.first().map(String::as_str) == Some("k")
                && s.get(1).map(String::as_str) == Some("1")
        }));
        assert_eq!(
            cleanup.tags.expiration().map(|ts| ts.as_secs()),
            Some(now + CHECKUP_PROBE_TTL_SECS)
        );
    }

    #[test]
    fn report_summary_computes_counts_and_worst_overall_status() {
        let make_step = |id: &'static str, status: CheckupStepStatus| CheckupStepResult {
            id,
            title: id.to_string(),
            status,
            detail: String::new(),
            latency_ms: Some(10),
        };

        let all_pass = RelayCheckupReport {
            relay_url: "wss://relay.example.com".to_string(),
            checked_at_secs: 1_750_000_000,
            rtt_ms: Some(42),
            nip11_name: Some("Test".to_string()),
            nip11_supported_nips: vec![1, 11, 42, 50],
            steps: vec![
                make_step("connect", CheckupStepStatus::Pass),
                make_step("nip11", CheckupStepStatus::Pass),
                make_step("nip09_cleanup", CheckupStepStatus::Skipped),
            ],
            transcript: Vec::new(),
        };
        let s1 = all_pass.summary();
        assert_eq!(s1.pass_count, 2);
        assert_eq!(s1.warn_count, 0);
        assert_eq!(s1.fail_count, 0);
        assert_eq!(s1.skipped_count, 1);
        assert_eq!(s1.overall, CheckupStepStatus::Pass);

        let with_warn = RelayCheckupReport {
            steps: vec![
                make_step("connect", CheckupStepStatus::Pass),
                make_step("dm_privacy", CheckupStepStatus::Warn),
            ],
            ..all_pass.clone()
        };
        assert_eq!(with_warn.summary().overall, CheckupStepStatus::Warn);

        let with_fail = RelayCheckupReport {
            steps: vec![
                make_step("connect", CheckupStepStatus::Pass),
                make_step("dm_privacy", CheckupStepStatus::Warn),
                make_step("write_readback", CheckupStepStatus::Fail),
            ],
            ..all_pass
        };
        let s3 = with_fail.summary();
        assert_eq!(s3.pass_count, 1);
        assert_eq!(s3.warn_count, 1);
        assert_eq!(s3.fail_count, 1);
        assert_eq!(s3.overall, CheckupStepStatus::Fail);
    }

    #[test]
    fn checkup_admit_policy_allows_only_target_relay_and_honors_allow_auth() {
        let target = RelayUrl::parse("wss://target.example.com/").unwrap();
        let other = RelayUrl::parse("wss://other.example.com/").unwrap();
        let same_no_slash = RelayUrl::parse("wss://target.example.com").unwrap();

        let authed = CheckupAdmitPolicy::new(&target, true);
        assert!(authed.matches_target(&target));
        assert!(authed.matches_target(&same_no_slash));
        assert!(!authed.matches_target(&other));
        assert!(authed.allow_auth);

        let anon = CheckupAdmitPolicy::new(&target, false);
        assert!(!anon.allow_auth);
    }
}
