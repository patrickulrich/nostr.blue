//! Standalone ephemeral local Nostr relay + HTTP fixture control server for
//! Playwright browser E2E tests (`e2e/`).
//!
//! Run with:
//!   cargo run --example e2e_relay --no-default-features --features desktop
//!
//! Prints one JSON ready line to stdout:
//!   {"relay_url":"ws://127.0.0.1:...","control_url":"http://127.0.0.1:...","accounts":{...}}
//!
//! Control endpoints (loopback HTTP/1.1 only):
//!   GET  /health            -> {"ok":true,"relay_url":"..."}
//!   GET  /fixtures          -> deterministic test accounts (alice, bob, charlie)
//!   POST /seed              -> seed named scenarios, raw events, or single live note
//!   GET  /events?kind=1...  -> query events currently stored on the relay
//!   POST /reset             -> restart relay on the same port with empty state

#![allow(clippy::disallowed_methods)] // standalone E2E fixture server, not app code

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use nostr::event::{Event, EventBuilder, FinalizeEvent, FinalizeUnsignedEvent, Kind, Tag};
use nostr::filter::Filter;
use nostr::key::{Keys, PublicKey, SecretKey};
use nostr::nips::nip19::ToBech32;
use nostr::nips::nip44;
use nostr::types::Timestamp;
use nostr_sdk::authenticator::SignerAuthenticator;
use nostr_sdk::client::Client;
use nostr_sdk::local_relay::{LocalRelay, LocalRelayBuilder, LocalRelayBuilderNip42};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;

#[derive(Clone, Serialize)]
struct TestAccountInfo {
    name: &'static str,
    pubkey: String,
    npub: String,
    nsec: String,
}

#[derive(Clone)]
struct TestAccounts {
    alice: Keys,
    bob: Keys,
    charlie: Keys,
}

impl TestAccounts {
    fn deterministic() -> Self {
        let mk = |byte: u8| {
            let mut raw = [byte; 32];
            raw[0] = 0x11;
            raw[31] = byte.max(1);
            Keys::new(SecretKey::from_slice(&raw).expect("valid fixed test key"))
        };
        Self {
            alice: mk(0xA1),
            bob: mk(0xB2),
            charlie: mk(0xC3),
        }
    }

    fn by_name(&self, name: &str) -> &Keys {
        match name.to_ascii_lowercase().as_str() {
            "bob" => &self.bob,
            "charlie" => &self.charlie,
            _ => &self.alice,
        }
    }

    fn info_map(&self) -> serde_json::Value {
        let info = |name: &'static str, k: &Keys| TestAccountInfo {
            name,
            pubkey: k.public_key().to_hex(),
            npub: k.public_key().to_bech32().unwrap_or_default(),
            nsec: k.secret_key().to_bech32().unwrap_or_default(),
        };
        serde_json::json!({
            "alice": info("Alice", &self.alice),
            "bob": info("Bob", &self.bob),
            "charlie": info("Charlie", &self.charlie),
        })
    }
}

struct RelayState {
    port: u16,
    relay: LocalRelay,
    accounts: TestAccounts,
}

impl RelayState {
    async fn start(requested_port: Option<u16>) -> Result<Self, Box<dyn std::error::Error>> {
        let builder = match requested_port {
            Some(port) => LocalRelayBuilder::default().port(port),
            None => LocalRelayBuilder::default(),
        };
        let relay = builder.build();
        relay.run().await?;
        let url = relay.url().await;
        let port = url
            .as_str()
            .rsplit(':')
            .next()
            .and_then(|s| s.trim_end_matches('/').parse::<u16>().ok())
            .ok_or("failed to determine assigned relay port")?;
        Ok(Self {
            port,
            relay,
            accounts: TestAccounts::deterministic(),
        })
    }

    async fn reset(&mut self, nip42: bool, auth_dm: bool) -> Result<(), String> {
        self.relay.shutdown();
        tokio::time::sleep(Duration::from_millis(40)).await;
        let mut builder = LocalRelayBuilder::default().port(self.port);
        if nip42 {
            builder = builder.nip42(LocalRelayBuilderNip42::read_and_write());
        }
        if auth_dm {
            builder = builder.auth_dm(true);
        }
        let fresh = builder.build();
        fresh
            .run()
            .await
            .map_err(|e| format!("failed to restart relay on port {}: {e}", self.port))?;
        self.relay = fresh;
        Ok(())
    }

    async fn relay_url(&self) -> String {
        self.relay.url().await.to_string()
    }

    async fn add_events(&self, events: Vec<Event>) -> Result<usize, String> {
        let mut added = 0usize;
        for ev in events {
            self.relay
                .add_event(ev)
                .await
                .map_err(|e| format!("add_event failed: {e}"))?;
            added += 1;
        }
        Ok(added)
    }

    async fn query_events(&self, kind: Option<u16>, limit: usize) -> Result<Vec<Event>, String> {
        let url = self.relay_url().await;
        let client = Client::builder()
            .authenticator(SignerAuthenticator::new(self.accounts.alice.clone()))
            .build();
        client
            .add_relay(&url)
            .await
            .map_err(|e| format!("add_relay failed: {e}"))?;
        client.connect().await;
        let mut filter = Filter::new().limit(limit);
        if let Some(k) = kind {
            filter = filter.kind(Kind::from(k));
        }
        use futures::StreamExt;
        let mut stream = client
            .stream_events(filter)
            .timeout(Duration::from_secs(3))
            .await
            .map_err(|e| format!("stream_events failed: {e}"))?;
        let mut seen = std::collections::HashSet::new();
        let mut events = Vec::new();
        while let Some((_relay_url, res)) = stream.next().await {
            if let Ok(event) = res
                && seen.insert(event.id)
            {
                events.push(event);
            }
        }
        client.shutdown().await;
        Ok(events)
    }
}

fn build_profile(keys: &Keys, name: &str, about: &str, ts: u64) -> Event {
    let content = serde_json::json!({
        "name": name,
        "display_name": name,
        "about": about,
    })
    .to_string();
    EventBuilder::new(Kind::Metadata, content)
        .custom_created_at(Timestamp::from(ts))
        .finalize(keys)
        .expect("sign profile")
}

fn build_note(keys: &Keys, content: &str, tags: Vec<Tag>, ts: u64) -> Event {
    EventBuilder::new(Kind::TextNote, content)
        .tags(tags)
        .custom_created_at(Timestamp::from(ts))
        .finalize(keys)
        .expect("sign note")
}

fn build_base_scenario(accounts: &TestAccounts) -> Vec<Event> {
    let now = Timestamp::now().as_secs();
    let mut events = Vec::new();

    // Kind 0 profiles
    events.push(build_profile(&accounts.alice, "Alice E2E", "Alice test account", now - 300));
    events.push(build_profile(&accounts.bob, "Bob E2E", "Bob test account", now - 290));
    events.push(build_profile(&accounts.charlie, "Charlie E2E", "Charlie test account", now - 280));

    // Kind 3 contact lists: Alice follows Bob; Bob follows Charlie
    let alice_contacts = EventBuilder::new(Kind::ContactList, "")
        .tag(Tag::public_key(accounts.bob.public_key()))
        .custom_created_at(Timestamp::from(now - 250))
        .finalize(&accounts.alice)
        .expect("sign alice contacts");
    events.push(alice_contacts);

    let bob_contacts = EventBuilder::new(Kind::ContactList, "")
        .tag(Tag::public_key(accounts.charlie.public_key()))
        .custom_created_at(Timestamp::from(now - 240))
        .finalize(&accounts.bob)
        .expect("sign bob contacts");
    events.push(bob_contacts);

    // Kind 1 notes across authors (newest first)
    events.push(build_note(
        &accounts.bob,
        "Hello from Bob on the local E2E relay! #nostrblue",
        vec![Tag::hashtag("nostrblue")],
        now - 30,
    ));
    events.push(build_note(
        &accounts.alice,
        "Alice root note for thread and viewer tests",
        vec![],
        now - 60,
    ));
    events.push(build_note(
        &accounts.charlie,
        "Charlie global post containing spamword-e2e for mute filtering",
        vec![],
        now - 90,
    ));
    events.push(build_note(
        &accounts.bob,
        "Second note from Bob for pagination checks",
        vec![],
        now - 120,
    ));

    // Kind 30023 long-form article
    let article = EventBuilder::new(
        Kind::LongFormTextNote,
        "# E2E Test Article\n\nRendered from the local ephemeral relay.",
    )
    .tag(Tag::identifier("e2e-article-1"))
    .tag(Tag::parse(["title", "E2E Test Article"]).expect("title tag"))
    .tag(Tag::parse(["summary", "Deterministic article fixture"]).expect("summary tag"))
    .tag(Tag::parse(["published_at", &(now - 100).to_string()]).expect("pub tag"))
    .custom_created_at(Timestamp::from(now - 100))
    .finalize(&accounts.bob)
    .expect("sign article");
    events.push(article);

    // Kind 1068 NIP-88 Poll (open)
    let poll = EventBuilder::new(Kind::Custom(1068), "Best E2E test relay setup?")
        .tag(Tag::parse(["option", "opt1", "Local MockRelay"]).expect("opt1"))
        .tag(Tag::parse(["option", "opt2", "Public relay"]).expect("opt2"))
        .tag(Tag::parse(["polltype", "singlechoice"]).expect("polltype"))
        .tag(Tag::parse(["endsAt", &(now + 86_400).to_string()]).expect("endsAt"))
        .custom_created_at(Timestamp::from(now - 45))
        .finalize(&accounts.bob)
        .expect("sign poll");
    let poll_id = poll.id;
    events.push(poll);

    // Kind 1018 NIP-88 vote from Charlie
    let vote = EventBuilder::new(Kind::Custom(1018), "")
        .tag(Tag::event(poll_id))
        .tag(Tag::parse(["response", "opt1"]).expect("response"))
        .custom_created_at(Timestamp::from(now - 40))
        .finalize(&accounts.charlie)
        .expect("sign vote");
    events.push(vote);

    // Kind 6969 Zap Poll (open)
    let zap_poll = EventBuilder::new(Kind::Custom(6969), "Zap poll E2E question?")
        .tag(Tag::parse(["poll_option", "0", "Option Alpha"]).expect("po0"))
        .tag(Tag::parse(["poll_option", "1", "Option Beta"]).expect("po1"))
        .tag(Tag::parse(["closed_at", &(now + 86_400).to_string()]).expect("closed_at"))
        .custom_created_at(Timestamp::from(now - 35))
        .finalize(&accounts.alice)
        .expect("sign zap poll");
    events.push(zap_poll);

    events
}

fn build_gift_wrapped_dm(
    sender: &Keys,
    receiver: PublicKey,
    content: &str,
    rumor_ts: u64,
    wrap_ts: u64,
) -> Event {
    let mut rumor = EventBuilder::new(Kind::PrivateDirectMessage, content)
        .tag(Tag::public_key(receiver))
        .custom_created_at(Timestamp::from(rumor_ts))
        .finalize_unsigned(sender.public_key());
    rumor.ensure_id();

    let seal_content = nip44::encrypt(
        sender.secret_key(),
        &receiver,
        serde_json::to_string(&rumor).expect("serialize rumor"),
        nip44::Version::default(),
    )
    .expect("encrypt seal");
    let seal = EventBuilder::new(Kind::Seal, seal_content)
        .custom_created_at(Timestamp::from(wrap_ts))
        .finalize(sender)
        .expect("sign seal");

    let ephemeral = Keys::generate();
    let wrap_content = nip44::encrypt(
        ephemeral.secret_key(),
        &receiver,
        serde_json::to_string(&seal).expect("serialize seal"),
        nip44::Version::default(),
    )
    .expect("encrypt wrap");
    EventBuilder::new(Kind::GiftWrap, wrap_content)
        .tag(Tag::public_key(receiver))
        .custom_created_at(Timestamp::from(wrap_ts))
        .finalize(&ephemeral)
        .expect("sign wrap")
}

fn build_dms_scenario(accounts: &TestAccounts, relay_url: &str) -> Vec<Event> {
    let now = Timestamp::now().as_secs();
    let mut events = build_base_scenario(accounts);
    // Keep Charlie strictly outside Alice's 2-hop WoT so Bob lands in Known
    // while Charlie lands in Requests deterministically.
    events.retain(|e| !(e.kind == Kind::ContactList && e.pubkey == accounts.bob.public_key()));

    // Kind 10002 (NIP-65) and Kind 10050 (NIP-17 DM inbox relays) for Alice, Bob, Charlie
    for (idx, keys) in [&accounts.alice, &accounts.bob, &accounts.charlie]
        .into_iter()
        .enumerate()
    {
        let ts = now - 200 - (idx as u64);
        let nip65 = EventBuilder::new(Kind::RelayList, "")
            .tag(Tag::parse(["r", relay_url]).expect("r tag"))
            .custom_created_at(Timestamp::from(ts))
            .finalize(keys)
            .expect("sign kind 10002");
        events.push(nip65);

        let dm_relays = EventBuilder::new(Kind::Custom(10050), "")
            .tag(Tag::parse(["relay", relay_url]).expect("relay tag"))
            .custom_created_at(Timestamp::from(ts))
            .finalize(keys)
            .expect("sign kind 10050");
        events.push(dm_relays);
    }

    // Recent NIP-17 DM from Bob (followed -> Known tab) to Alice
    events.push(build_gift_wrapped_dm(
        &accounts.bob,
        accounts.alice.public_key(),
        "Hello Alice via NIP-17 E2E!",
        now - 120,
        now - 100,
    ));

    // Older (>48h) NIP-17 DM from Charlie (not followed -> Requests tab) to Alice
    // so E2E verifies Refresh preserves older history instead of wiping it.
    let five_days_ago = now.saturating_sub(5 * 24 * 60 * 60);
    events.push(build_gift_wrapped_dm(
        &accounts.charlie,
        accounts.alice.public_key(),
        "Older message from Charlie preserved across refresh",
        five_days_ago,
        five_days_ago,
    ));

    events
}

fn build_long_feed_scenario(accounts: &TestAccounts, count: usize) -> Vec<Event> {
    let now = Timestamp::now().as_secs();
    let mut events = vec![
        build_profile(&accounts.alice, "Alice E2E", "Alice", now - 5000),
        build_profile(&accounts.bob, "Bob E2E", "Bob", now - 5000),
    ];
    for i in 0..count {
        let keys = if i % 2 == 0 {
            &accounts.alice
        } else {
            &accounts.bob
        };
        let ts = now.saturating_sub(10 + (i as u64) * 5);
        events.push(build_note(
            keys,
            &format!("Long feed item #{i:03} for sliding window test"),
            vec![],
            ts,
        ));
    }
    events
}

#[derive(Deserialize, Default)]
struct ResetRequest {
    #[serde(default)]
    nip42: bool,
    #[serde(default)]
    auth_dm: bool,
}

#[derive(Deserialize)]
struct SeedRequest {
    scenario: Option<String>,
    count: Option<usize>,
    events: Option<Vec<Event>>,
    note: Option<SeedNote>,
}

#[derive(Deserialize)]
struct SeedNote {
    author: Option<String>,
    content: String,
    kind: Option<u16>,
    tags: Option<Vec<Vec<String>>>,
    created_at: Option<u64>,
}

async fn write_http_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    body: &str,
) {
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: application/json\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Allow-Methods: GET, POST, OPTIONS\r\n\
         Access-Control-Allow-Headers: Content-Type\r\n\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes()).await;
}

async fn read_http_request(stream: &mut TcpStream) -> Result<(String, String, String), String> {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    let header_end;
    loop {
        let n = stream
            .read(&mut tmp)
            .await
            .map_err(|e| format!("read error: {e}"))?;
        if n == 0 {
            return Err("unexpected EOF".to_string());
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
        if buf.len() > 2 * 1024 * 1024 {
            return Err("headers too large".to_string());
        }
    }

    let head = std::str::from_utf8(&buf[..header_end]).map_err(|e| e.to_string())?;
    let mut lines = head.lines();
    let request_line = lines.next().ok_or("empty request line")?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().ok_or("missing method")?.to_string();
    let target = parts.next().ok_or("missing target")?.to_string();

    let mut content_len = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':')
            && k.eq_ignore_ascii_case("content-length") {
                content_len = v.trim().parse::<usize>().unwrap_or(0);
            }
    }
    if content_len > 16 * 1024 * 1024 {
        return Err("body too large".to_string());
    }

    while buf.len() < header_end + content_len {
        let n = stream
            .read(&mut tmp)
            .await
            .map_err(|e| format!("body read error: {e}"))?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let body = String::from_utf8_lossy(&buf[header_end..buf.len().min(header_end + content_len)])
        .to_string();
    Ok((method, target, body))
}

async fn handle_connection(mut stream: TcpStream, state: Arc<Mutex<RelayState>>) {
    let Ok((method, target, body)) = read_http_request(&mut stream).await else {
        write_http_response(&mut stream, 400, "Bad Request", r#"{"error":"bad request"}"#).await;
        return;
    };

    if method == "OPTIONS" {
        write_http_response(&mut stream, 200, "OK", "{}").await;
        return;
    }

    let (path, query) = target.split_once('?').unwrap_or((&target, ""));

    match (method.as_str(), path) {
        ("GET", "/health") => {
            let guard = state.lock().await;
            let relay_url = guard.relay_url().await;
            let resp = serde_json::json!({ "ok": true, "relay_url": relay_url }).to_string();
            write_http_response(&mut stream, 200, "OK", &resp).await;
        }
        ("GET", "/fixtures") => {
            let guard = state.lock().await;
            let resp = serde_json::json!({
                "relay_url": guard.relay_url().await,
                "accounts": guard.accounts.info_map(),
            })
            .to_string();
            write_http_response(&mut stream, 200, "OK", &resp).await;
        }
        ("POST", "/reset") => {
            let req: ResetRequest = if body.trim().is_empty() {
                ResetRequest::default()
            } else {
                serde_json::from_str(&body).unwrap_or_default()
            };
            let mut guard = state.lock().await;
            match guard.reset(req.nip42, req.auth_dm).await {
                Ok(()) => {
                    let resp = serde_json::json!({
                        "ok": true,
                        "relay_url": guard.relay_url().await,
                        "nip42": req.nip42,
                        "auth_dm": req.auth_dm,
                    })
                    .to_string();
                    write_http_response(&mut stream, 200, "OK", &resp).await;
                }
                Err(e) => {
                    let resp = serde_json::json!({ "error": e }).to_string();
                    write_http_response(&mut stream, 500, "Internal Server Error", &resp).await;
                }
            }
        }
        ("POST", "/seed") => {
            let req: SeedRequest = match serde_json::from_str(&body) {
                Ok(r) => r,
                Err(e) => {
                    let resp = serde_json::json!({ "error": format!("invalid json: {e}") }).to_string();
                    write_http_response(&mut stream, 400, "Bad Request", &resp).await;
                    return;
                }
            };
            let guard = state.lock().await;
            let mut to_add = Vec::new();
            if let Some(scenario) = req.scenario.as_deref() {
                match scenario {
                    "base" => to_add.extend(build_base_scenario(&guard.accounts)),
                    "dms" => {
                        let url = guard.relay_url().await;
                        to_add.extend(build_dms_scenario(&guard.accounts, &url));
                    }
                    "long_feed" => {
                        to_add.extend(build_long_feed_scenario(
                            &guard.accounts,
                            req.count.unwrap_or(250),
                        ));
                    }
                    other => {
                        let resp = serde_json::json!({ "error": format!("unknown scenario: {other}") }).to_string();
                        write_http_response(&mut stream, 400, "Bad Request", &resp).await;
                        return;
                    }
                }
            }
            if let Some(raw_events) = req.events {
                to_add.extend(raw_events);
            }
            if let Some(note) = req.note {
                let keys = guard
                    .accounts
                    .by_name(note.author.as_deref().unwrap_or("alice"));
                let kind = Kind::from(note.kind.unwrap_or(1));
                let mut builder = EventBuilder::new(kind, note.content);
                if let Some(raw_tags) = note.tags {
                    for raw in raw_tags {
                        if let Ok(tag) = Tag::parse(raw) {
                            builder = builder.tag(tag);
                        }
                    }
                }
                if let Some(ts) = note.created_at {
                    builder = builder.custom_created_at(Timestamp::from(ts));
                }
                match builder.finalize(keys) {
                    Ok(ev) => to_add.push(ev),
                    Err(e) => {
                        let resp = serde_json::json!({ "error": format!("sign failed: {e}") }).to_string();
                        write_http_response(&mut stream, 400, "Bad Request", &resp).await;
                        return;
                    }
                }
            }
            let ids: Vec<String> = to_add.iter().map(|e| e.id.to_hex()).collect();
            match guard.add_events(to_add).await {
                Ok(added) => {
                    let resp = serde_json::json!({ "added": added, "ids": ids }).to_string();
                    write_http_response(&mut stream, 200, "OK", &resp).await;
                }
                Err(e) => {
                    let resp = serde_json::json!({ "error": e }).to_string();
                    write_http_response(&mut stream, 500, "Internal Server Error", &resp).await;
                }
            }
        }
        ("GET", "/events") => {
            let mut kind: Option<u16> = None;
            let mut limit: usize = 100;
            for pair in query.split('&') {
                if let Some((k, v)) = pair.split_once('=') {
                    match k {
                        "kind" => kind = v.parse::<u16>().ok(),
                        "limit" => {
                            if let Ok(l) = v.parse::<usize>() {
                                limit = l.clamp(1, 500);
                            }
                        }
                        _ => {}
                    }
                }
            }
            let guard = state.lock().await;
            match guard.query_events(kind, limit).await {
                Ok(events) => {
                    let resp = serde_json::to_string(&events).unwrap_or_else(|_| "[]".to_string());
                    write_http_response(&mut stream, 200, "OK", &resp).await;
                }
                Err(e) => {
                    let resp = serde_json::json!({ "error": e }).to_string();
                    write_http_response(&mut stream, 500, "Internal Server Error", &resp).await;
                }
            }
        }
        _ => {
            write_http_response(&mut stream, 404, "Not Found", r#"{"error":"not found"}"#).await;
        }
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut relay_port: Option<u16> = None;
    let mut control_port: u16 = 0;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--relay-port" => {
                relay_port = args.next().and_then(|s| s.parse::<u16>().ok());
            }
            "--control-port" => {
                control_port = args.next().and_then(|s| s.parse::<u16>().ok()).unwrap_or(0);
            }
            _ => {}
        }
    }

    let state = RelayState::start(relay_port).await?;
    let relay_url = state.relay_url().await;
    let accounts_json = state.accounts.info_map();
    let shared = Arc::new(Mutex::new(state));

    let bind_addr: SocketAddr = ([127, 0, 0, 1], control_port).into();
    let listener = TcpListener::bind(bind_addr).await?;
    let local_addr = listener.local_addr()?;

    let ready = serde_json::json!({
        "relay_url": relay_url,
        "control_url": format!("http://127.0.0.1:{}", local_addr.port()),
        "accounts": accounts_json,
    });
    println!("{ready}");

    loop {
        let (stream, _) = listener.accept().await?;
        let st = Arc::clone(&shared);
        tokio::spawn(async move {
            handle_connection(stream, st).await;
        });
    }
}
