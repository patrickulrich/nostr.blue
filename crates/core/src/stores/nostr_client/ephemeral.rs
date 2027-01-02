//! Ephemeral clients: single-purpose, connected, thrown away.
//!
//! Used for throwaway scopes (NUT-18 payment transports, profile warmup)
//! where the main pool must not be touched. Every hand-rolled
//! `Client::builder().authenticator(...)` + add_relay + connect sequence
//! belongs here instead — 0.45 attaches signers at build time, and these
//! constructions are exactly what the migration broke.
use super::error::Error;
use nostr::key::Keys;
use nostr::types::url::RelayUrl;
use nostr_sdk::authenticator::SignerAuthenticator;
use nostr_sdk::client::Client;
use nostr_sdk::relay::RelayCapabilities;

/// Build a connected single-purpose client.
///
/// - attaches a throwaway `SignerAuthenticator` only when `keys` is `Some`
///   (pass `None` for read-only scopes so the SDK never triggers NIP-42 AUTH)
/// - attaches [`crate::services::admission_policy::EphemeralAdmissionPolicy`]
///   so ephemeral clients never invoke `auth_coordinator` or pop UI prompts
/// - adds every parseable relay URL with the same capability set
///   (READ for listening scopes, WRITE for send-only scopes)
/// - connects before returning
///
/// Fails only when no relay URL parses. The client disconnects when its last
/// reference drops.
pub async fn ephemeral_client(
    keys: Option<Keys>,
    relay_urls: &[String],
    caps: RelayCapabilities,
) -> Result<Client, Error> {
    let mut builder = Client::builder()
        .relay_limits(crate::services::admission_policy::relay_limits())
        .admit_policy(crate::services::admission_policy::EphemeralAdmissionPolicy);
    if let Some(keys) = keys {
        builder = builder.authenticator(SignerAuthenticator::new(keys));
    }
    let client = super::apply_ephemeral_proxy_to_client_builder(builder).build();
    let mut added = 0usize;
    for url in relay_urls {
        if !crate::stores::relay::coverage::is_connectable_public_relay_url(url.as_str()) {
            log::warn!("ephemeral_client: skipping non-public or unconnectable relay URL '{url}'");
            continue;
        }
        let Ok(relay_url) = RelayUrl::parse(url.as_str()) else {
            log::warn!("ephemeral_client: skipping invalid relay URL '{url}'");
            continue;
        };
        match client.add_relay(relay_url).capabilities(caps).await {
            Ok(true) => added += 1,
            Ok(false) => {
                log::debug!("ephemeral_client: relay '{url}' already present in ephemeral pool");
            }
            Err(e) => log::warn!("ephemeral_client: failed to add relay '{url}': {e}"),
        }
    }
    if added == 0 {
        return Err(Error::Relay(
            "no valid relays for ephemeral client".to_string(),
        ));
    }
    client.connect().await;
    Ok(client)
}

/// Typed outcome failure for an ephemeral one-shot Nostr request/response RPC
/// (e.g., CLINK `kind:21001` offer requests and `kind:21002` debit requests).
///
/// Crucially distinguishes pre-publish failures (`NoRelays`, `Connect`,
/// `Subscribe`, `PublishFailed`) — where the remote service never received the
/// request and retries are safe — from post-publish uncertainty (`TimedOut`,
/// `StreamClosed`), where payment callers MUST treat the outcome as ambiguous
/// and never auto-retry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EphemeralRpcError {
    NoRelays,
    Connect(String),
    Subscribe(String),
    PublishFailed(String),
    TimedOut,
    StreamClosed,
}

impl std::fmt::Display for EphemeralRpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoRelays => f.write_str("No relays available for ephemeral RPC"),
            Self::Connect(e) => write!(f, "Failed to connect to ephemeral RPC relays: {e}"),
            Self::Subscribe(e) => write!(f, "Failed to subscribe for RPC response: {e}"),
            Self::PublishFailed(e) => write!(f, "Failed to publish RPC request: {e}"),
            Self::TimedOut => f.write_str("Timed out waiting for RPC response"),
            Self::StreamClosed => f.write_str("Relay stream closed before RPC response arrived"),
        }
    }
}

impl std::error::Error for EphemeralRpcError {}

/// Execute a listen-first ephemeral request/response round-trip over an already
/// configured [`Client`], always closing the watcher and shutting down `client`.
async fn ephemeral_request_response_with_client<P, F, Fut, T>(
    client: Client,
    request_event: &nostr::event::Event,
    response_filter: nostr::filter::Filter,
    timeout: std::time::Duration,
    context: &str,
    on_published: P,
    on_event: F,
) -> Result<T, EphemeralRpcError>
where
    P: FnOnce(),
    F: FnMut(nostr::event::Event) -> Fut,
    Fut: std::future::Future<Output = Option<T>>,
{
    use crate::stores::subscription_manager::{ReqWatcher, SubTarget, WatchEnd};

    client
        .connect()
        .and_wait(std::time::Duration::from_secs(4))
        .await;

    let mut watcher = match ReqWatcher::open(
        client.clone(),
        SubTarget::Auto(response_filter),
        None,
        context,
    )
    .await
    {
        Ok(w) => w,
        Err(e) => {
            client.shutdown().await;
            return Err(EphemeralRpcError::Subscribe(e));
        }
    };

    match client
        .send_event(request_event)
        .save_into_database(false)
        .broadcast()
        .await
    {
        Ok(output) if !output.success.is_empty() => {
            on_published();
        }
        Ok(output) => {
            let detail = output
                .failed
                .into_iter()
                .map(|(url, reason)| format!("{url}: {reason}"))
                .collect::<Vec<_>>()
                .join("; ");
            watcher.close().await;
            client.shutdown().await;
            return Err(EphemeralRpcError::PublishFailed(if detail.is_empty() {
                "No relay accepted the request event".to_string()
            } else {
                detail
            }));
        }
        Err(e) => {
            watcher.close().await;
            client.shutdown().await;
            return Err(EphemeralRpcError::PublishFailed(e.to_string()));
        }
    }

    let (answer, end) = watcher.wait(timeout, on_event).await;
    watcher.close().await;
    client.shutdown().await;

    match (answer, end) {
        (Some(val), _) => Ok(val),
        (None, WatchEnd::TimedOut) => Err(EphemeralRpcError::TimedOut),
        (None, _) => Err(EphemeralRpcError::StreamClosed),
    }
}

/// Execute a listen-first ephemeral request/response round-trip over `relay_urls`.
///
/// 1. Builds an isolated ephemeral client with `READ | WRITE` capabilities
///    (subject to [`crate::services::admission_policy::EphemeralAdmissionPolicy`])
///    and awaits relay handshake completion up to 4 seconds (`connect().and_wait`).
/// 2. Opens a [`crate::stores::subscription_manager::ReqWatcher`] BEFORE
///    publishing `request_event` so fast relays cannot deliver a reply before
///    the subscription is active.
/// 3. Broadcasts `request_event` with `.save_into_database(false)` so ephemeral
///    RPC events never pollute the local Nostr database.
/// 4. Waits up to `timeout` for `on_event` to return `Some(T)`.
/// 5. Always closes the watcher and shuts down the ephemeral client.
pub async fn ephemeral_request_response<F, Fut, T>(
    relay_urls: &[String],
    request_event: &nostr::event::Event,
    response_filter: nostr::filter::Filter,
    timeout: std::time::Duration,
    context: &str,
    on_event: F,
) -> Result<T, EphemeralRpcError>
where
    F: FnMut(nostr::event::Event) -> Fut,
    Fut: std::future::Future<Output = Option<T>>,
{
    ephemeral_request_response_with_on_published(
        relay_urls,
        request_event,
        response_filter,
        timeout,
        context,
        || {},
        on_event,
    )
    .await
}

/// Variant of [`ephemeral_request_response`] that invokes `on_published`
/// immediately after at least one relay accepts `request_event`, before
/// awaiting the response stream. Use this when replay-protection state (such
/// as a single-use pointer) must be durably persisted prior to the reply wait
/// so a crash or hard page reload mid-flight cannot allow reuse.
pub async fn ephemeral_request_response_with_on_published<P, F, Fut, T>(
    relay_urls: &[String],
    request_event: &nostr::event::Event,
    response_filter: nostr::filter::Filter,
    timeout: std::time::Duration,
    context: &str,
    on_published: P,
    on_event: F,
) -> Result<T, EphemeralRpcError>
where
    P: FnOnce(),
    F: FnMut(nostr::event::Event) -> Fut,
    Fut: std::future::Future<Output = Option<T>>,
{
    if relay_urls.is_empty() {
        return Err(EphemeralRpcError::NoRelays);
    }

    let client = ephemeral_client(
        None,
        relay_urls,
        RelayCapabilities::READ | RelayCapabilities::WRITE,
    )
    .await
    .map_err(|e| EphemeralRpcError::Connect(e.to_string()))?;

    ephemeral_request_response_with_client(
        client,
        request_event,
        response_filter,
        timeout,
        context,
        on_published,
        on_event,
    )
    .await
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use nostr::event::{EventBuilder, FinalizeEvent, Kind, Tag};
    use nostr::filter::Filter;
    use nostr_sdk::client::ClientNotification;
    use nostr_sdk::local_relay::MockRelay;
    use std::time::Duration;

    async fn mock_rpc_client(relay_url: &str) -> Client {
        let client = Client::default();
        client
            .add_relay(relay_url)
            .capabilities(RelayCapabilities::READ | RelayCapabilities::WRITE)
            .await
            .unwrap();
        client
    }

    #[tokio::test]
    async fn ephemeral_request_response_delivers_listen_first_and_filters_spoofed_authors() {
        let relay = MockRelay::run().await.expect("mock relay");
        let relay_url = relay.url().await.to_string();

        let requester = Keys::generate();
        let service = Keys::generate();
        let spoofer = Keys::generate();

        // Set up a mock service listener on the same relay before firing the RPC.
        let responder_client = Client::default();
        responder_client.add_relay(&relay_url).await.unwrap();
        responder_client
            .connect()
            .and_wait(Duration::from_secs(2))
            .await;
        let mut notifs = responder_client.notifications();
        let req_filter = Filter::new()
            .kind(Kind::Custom(21001))
            .pubkey(service.public_key());
        let sub_id = responder_client
            .subscribe(req_filter)
            .await
            .unwrap()
            .value;

        let service_keys = service.clone();
        let spoofer_keys = spoofer.clone();
        let responder_for_task = responder_client.clone();
        let responder_task = tokio::spawn(async move {
            use futures::StreamExt;
            while let Some(notif) = notifs.next().await {
                if let ClientNotification::Event {
                    subscription_id,
                    event,
                    ..
                } = notif
                    && subscription_id == sub_id
                    && event.kind == Kind::Custom(21001)
                {
                    // First send a spoofed reply from a different pubkey.
                    let spoofed = EventBuilder::new(Kind::Custom(21001), "spoofed")
                        .tag(Tag::public_key(event.pubkey))
                        .tag(Tag::event(event.id))
                        .finalize(&spoofer_keys)
                        .unwrap();
                    let _ = responder_for_task.send_event(&spoofed).broadcast().await;

                    // Then send the authentic service reply.
                    let valid = EventBuilder::new(Kind::Custom(21001), "authentic-reply")
                        .tag(Tag::public_key(event.pubkey))
                        .tag(Tag::event(event.id))
                        .finalize(&service_keys)
                        .unwrap();
                    let _ = responder_for_task.send_event(&valid).broadcast().await;
                    break;
                }
            }
        });

        let req_event = EventBuilder::new(Kind::Custom(21001), "offer-req")
            .tag(Tag::public_key(service.public_key()))
            .finalize(&requester)
            .unwrap();
        let resp_filter = Filter::new()
            .kind(Kind::Custom(21001))
            .pubkey(requester.public_key())
            .event(req_event.id);

        let rpc_client = mock_rpc_client(&relay_url).await;
        let expected_service = service.public_key();
        let result = ephemeral_request_response_with_client(
            rpc_client,
            &req_event,
            resp_filter,
            Duration::from_secs(5),
            "test_clink_rpc",
            || {},
            move |ev| async move {
                if ev.pubkey == expected_service && ev.verify().is_ok() {
                    Some(ev.content)
                } else {
                    None
                }
            },
        )
        .await;

        assert_eq!(result, Ok("authentic-reply".to_string()));
        let _ = responder_task.await;
        responder_client.shutdown().await;
    }

    #[tokio::test]
    async fn ephemeral_request_response_times_out_cleanly() {
        let relay = MockRelay::run().await.expect("mock relay");
        let relay_url = relay.url().await.to_string();

        let requester = Keys::generate();
        let service = Keys::generate();
        let req_event = EventBuilder::new(Kind::Custom(21001), "unanswered")
            .tag(Tag::public_key(service.public_key()))
            .finalize(&requester)
            .unwrap();
        let resp_filter = Filter::new()
            .kind(Kind::Custom(21001))
            .author(service.public_key())
            .pubkey(requester.public_key())
            .event(req_event.id);

        let rpc_client = mock_rpc_client(&relay_url).await;
        let published = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let published_flag = published.clone();
        let result: Result<String, EphemeralRpcError> = ephemeral_request_response_with_client(
            rpc_client,
            &req_event,
            resp_filter,
            Duration::from_millis(200),
            "test_clink_timeout",
            move || {
                published_flag.store(true, std::sync::atomic::Ordering::SeqCst);
            },
            |_ev| async { Some("unexpected".to_string()) },
        )
        .await;

        assert!(published.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(result, Err(EphemeralRpcError::TimedOut));
    }

    #[tokio::test]
    async fn ephemeral_request_response_rejects_empty_and_ssrf_loopback_relays() {
        let requester = Keys::generate();
        let req_event = EventBuilder::new(Kind::Custom(21001), "none")
            .finalize(&requester)
            .unwrap();
        let empty_res: Result<String, EphemeralRpcError> = ephemeral_request_response(
            &[],
            &req_event,
            Filter::new(),
            Duration::from_millis(100),
            "test_clink_empty",
            |_ev| async { Some("unexpected".to_string()) },
        )
        .await;
        assert_eq!(empty_res, Err(EphemeralRpcError::NoRelays));

        let _lock = crate::stores::nostr_client::proxy_test_lock();
        crate::services::admission_policy::seed_local_relays_for_tests(&["ws://127.0.0.1:7777"]);

        for ssrf_url in [
            "ws://127.0.0.1:8080",
            "ws://127.0.0.1:7777",
            "wss://127.0.0.1:8443",
            "wss://[::1]:8443",
            "wss://localhost:8443",
            "wss://foo.localhost:8443",
            "wss://169.254.169.254/",
            "wss://192.168.1.1/",
            "wss://[::ffff:127.0.0.1]:8443",
            "ws://relay.damus.io",
        ] {
            let res: Result<String, EphemeralRpcError> = ephemeral_request_response(
                &[ssrf_url.to_string()],
                &req_event,
                Filter::new(),
                Duration::from_millis(100),
                "test_clink_ssrf",
                |_ev| async { Some("unexpected".to_string()) },
            )
            .await;
            assert!(
                matches!(res, Err(EphemeralRpcError::Connect(_))),
                "ephemeral_request_response must reject SSRF/non-public relay {ssrf_url}, got {res:?}"
            );
        }

        crate::services::admission_policy::seed_local_relays_for_tests(&[]);
    }
}
