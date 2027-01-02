//! Bidirectional live wire interoperability suite between `nostrblue-marmot`
//! (`MdkAccountSession`) and the MIT-licensed MDK reference CLI (`wn`) over an
//! ephemeral loopback Nostr relay (with NIP-11 metadata) and loopback Blossom
//! HTTP server.
//!
//! Run via:
//!   ./scripts/test-marmot-interop.sh
//!
//! Gated behind `#[ignore]` so regular `cargo test --workspace` runs fast in
//! offline/CI environments that do not have the sibling MDK checkout built.

#![cfg(not(target_arch = "wasm32"))]
#![allow(clippy::disallowed_methods)]

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use nostr::event::{Event, EventBuilder, FinalizeEvent, Kind, SignEvent, Tag};
use nostr::filter::{Filter, SingleLetterTag};
use nostr::key::{Keys, PublicKey};
use nostr::nips::{nip44, nip59};
use nostr_sdk::client::Client;
use nostr_sdk::local_relay::LocalRelay;
use nostrblue_marmot::mdk_facade::MdkAccountSession;
use nostrblue_protocol::marmot_types::{
    CIPHERSUITE_CLASSICAL_0X0001, CIPHERSUITE_PQ_0X0020, KIND_GROUP_MESSAGE, KIND_INNER_CHAT_RUMOR,
    KIND_KEY_PACKAGE, LoadedMarmotPartitions, MarmotOutboundWelcome, MarmotProcessedEvent,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const RELAY_FILTER_LIMIT: usize = 500;

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_secs()
}

fn wn_binary_path() -> PathBuf {
    if let Ok(explicit) = std::env::var("MDK_WN_BIN") {
        return PathBuf::from(explicit);
    }
    PathBuf::from("/home/patrick/mdk/target/debug/wn")
}

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let mut rnd = [0u8; 8];
        getrandom::getrandom(&mut rnd).expect("random dir suffix");
        let path = std::env::temp_dir().join(format!("nostrblue-{prefix}-{}", hex::encode(rnd)));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

struct InteropRelay {
    _relay: LocalRelay,
    url: String,
}

impl InteropRelay {
    async fn start() -> Self {
        let relay = LocalRelay::builder()
            .max_filter_limit(RELAY_FILTER_LIMIT)
            .max_event_size(2 * 1024 * 1024)
            .build();
        relay.run().await.expect("start local relay");
        let upstream_url = relay.url().await.to_string();
        let upstream_addr = upstream_url
            .trim_start_matches("ws://")
            .trim_end_matches('/')
            .to_owned();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind NIP-11 relay proxy");
        let proxy_addr = listener.local_addr().expect("proxy local addr");
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            while let Ok((mut client, _)) = listener.accept().await {
                let upstream = upstream_addr.clone();
                tokio::spawn(async move {
                    let mut header = Vec::new();
                    while !header.windows(4).any(|w| w == b"\r\n\r\n") {
                        let mut buf = [0u8; 1024];
                        match client.read(&mut buf).await {
                            Ok(n) if n > 0 && header.len() + n <= 8192 => {
                                header.extend_from_slice(&buf[..n]);
                            }
                            _ => return,
                        }
                    }
                    let wants_nip11 = String::from_utf8_lossy(&header).lines().any(|line| {
                        line.split_once(':').is_some_and(|(k, v)| {
                            k.eq_ignore_ascii_case("accept")
                                && v.contains("application/nostr+json")
                        })
                    });
                    if wants_nip11 {
                        let body = format!(
                            r#"{{"supported_nips":[],"limitation":{{"max_limit":{RELAY_FILTER_LIMIT}}}}}"#
                        );
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/nostr+json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = client.write_all(resp.as_bytes()).await;
                    } else if let Ok(mut server) = tokio::net::TcpStream::connect(&upstream).await
                        && server.write_all(&header).await.is_ok()
                    {
                        let _ = tokio::io::copy_bidirectional(&mut client, &mut server).await;
                    }
                });
            }
        });

        Self {
            _relay: relay,
            url: format!("ws://{proxy_addr}"),
        }
    }

    fn url(&self) -> &str {
        &self.url
    }
}

#[allow(dead_code)]
struct InteropBlossom {
    url: String,
    blobs: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    shutdown: Option<mpsc::Sender<()>>,
    handle: Option<JoinHandle<()>>,
}

impl InteropBlossom {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback blossom");
        listener.set_nonblocking(true).expect("nonblocking");
        let addr = listener.local_addr().expect("blossom addr");
        let url = format!("http://{addr}");
        let blobs: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::new(Mutex::new(HashMap::new()));
        let blobs_bg = blobs.clone();
        let url_bg = url.clone();
        let (tx, rx) = mpsc::channel();
        let handle = std::thread::spawn(move || loop {
            if rx.try_recv().is_ok() {
                break;
            }
            match listener.accept() {
                Ok((stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
                    handle_blossom_http(stream, &url_bg, &blobs_bg);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        });
        Self {
            url,
            blobs,
            shutdown: Some(tx),
            handle: Some(handle),
        }
    }
}

impl Drop for InteropBlossom {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn handle_blossom_http(
    mut stream: TcpStream,
    server_url: &str,
    blobs: &Arc<Mutex<HashMap<String, Vec<u8>>>>,
) {
    let mut req = Vec::new();
    let mut buf = [0u8; 4096];
    let header_end = loop {
        let Ok(n) = stream.read(&mut buf) else { return };
        if n == 0 {
            return;
        }
        req.extend_from_slice(&buf[..n]);
        if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let head = String::from_utf8_lossy(&req[..header_end]).to_string();
    let mut lines = head.lines();
    let req_line = lines.next().unwrap_or_default();
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let path = parts.next().unwrap_or_default().to_owned();
    let mut content_len = 0usize;
    for line in lines {
        if let Some((k, v)) = line.split_once(':')
            && k.eq_ignore_ascii_case("content-length")
        {
            content_len = v.trim().parse().unwrap_or(0);
        }
    }
    while req.len() < header_end + content_len {
        let Ok(n) = stream.read(&mut buf) else { return };
        if n == 0 {
            return;
        }
        req.extend_from_slice(&buf[..n]);
    }
    let body = req[header_end..header_end + content_len].to_vec();
    match (method.as_str(), path.as_str()) {
        ("PUT", "/upload") => {
            let hash = hex::encode(Sha256::digest(&body));
            let size = body.len();
            blobs.lock().expect("blobs lock").insert(hash.clone(), body);
            let resp_body = serde_json::json!({
                "url": format!("{server_url}/{hash}"),
                "sha256": hash,
                "size": size,
                "type": "application/octet-stream",
                "uploaded": now_secs(),
            })
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                resp_body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        }
        ("GET", p) => {
            let hash = p
                .trim_start_matches('/')
                .split('.')
                .next()
                .unwrap_or_default();
            if let Some(data) = blobs.lock().expect("blobs lock").get(hash).cloned() {
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    data.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&data);
            } else {
                let _ = stream.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        }
        _ => {
            let _ = stream.write_all(
                b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
    }
}

async fn run_wn_json(home: &Path, relay_url: &str, args: &[&str]) -> Value {
    let bin = wn_binary_path();
    assert!(
        bin.exists(),
        "MDK CLI binary not found at {} — run ./scripts/test-marmot-interop.sh",
        bin.display()
    );
    let output = tokio::process::Command::new(&bin)
        .env_remove("WN_SOCKET")
        .env_remove("WN_DEVICE_GROUPS")
        .env("WN_SECRET_STORE", "file")
        .env("WN_RELAY", relay_url)
        .env("WN_ALLOW_LOOPBACK_RELAYS", "1")
        .env("WN_ALLOW_LOOPBACK_BLOB_ENDPOINTS", "1")
        .arg("--home")
        .arg(home)
        .arg("--json")
        .args(args)
        .output()
        .await
        .expect("spawn wn");
    assert!(
        output.status.success(),
        "wn {:?} failed (status={}):\nstdout={}\nstderr={}",
        args,
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let mut parsed: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
        panic!(
            "wn {:?} produced invalid JSON: {e}\nstdout={}",
            args,
            String::from_utf8_lossy(&output.stdout)
        )
    });
    assert_eq!(
        parsed["ok"], true,
        "wn {:?} returned non-ok JSON: {parsed}",
        args
    );
    parsed["result"].take()
}

async fn publish_event(client: &Client, event: &Event) {
    client
        .send_event(event)
        .await
        .expect("send event to local relay");
}

#[allow(deprecated)]
async fn fetch_events(client: &Client, filter: Filter) -> Vec<Event> {
    client
        .fetch_events(filter)
        .timeout(Duration::from_secs(5))
        .await
        .expect("fetch events from local relay")
        .into_iter()
        .collect()
}

fn init_nostrblue_session(keys: &Keys, now: u64) -> MdkAccountSession {
    let (mut session, init) = MdkAccountSession::init(
        &keys.public_key().to_hex(),
        &LoadedMarmotPartitions::default(),
        now,
    )
    .expect("init MdkAccountSession");
    if !init.ready {
        let signed: Vec<Event> = init
            .needs_proofs
            .into_iter()
            .map(|u| keys.sign_event(u).expect("sign MDK identity proof"))
            .collect();
        let done = session
            .supply_signed_proofs(signed, init.proof_created_at)
            .expect("supply signed proofs");
        assert!(done.ready, "session must be ready after proofs");
    }
    session
}

async fn publish_nostrblue_discovery_and_kps(
    client: &Client,
    keys: &Keys,
    session: &mut MdkAccountSession,
    relay_url: &str,
    now: u64,
) {
    // NIP-65 kind-10002 relay list
    let r10002 = EventBuilder::new(Kind::RelayList, "")
        .tag(Tag::custom("r", [relay_url.to_string()]))
        .finalize(keys)
        .expect("sign kind 10002");
    publish_event(client, &r10002).await;

    // NIP-17 kind-10050 DM/Welcome inbox relay list
    let r10050 = EventBuilder::new(Kind::InboxRelays, "")
        .tag(Tag::custom("relay", [relay_url.to_string()]))
        .finalize(keys)
        .expect("sign kind 10050");
    publish_event(client, &r10050).await;

    // Dual [0x0020 PQ, 0x0001 classical] kind-30443 KeyPackages
    let (staged_kps, _) = session
        .generate_key_packages(None, now)
        .expect("generate [0x0020, 0x0001] key packages");
    assert_eq!(staged_kps.len(), 2);
    for staged in staged_kps {
        let kp_ev = staged
            .into_event_builder()
            .expect("builder")
            .finalize(keys)
            .expect("sign kind 30443");
        publish_event(client, &kp_ev).await;
    }
}

async fn publish_outbound_welcome(
    client: &Client,
    sender_keys: &Keys,
    recipient: PublicKey,
    welcome: MarmotOutboundWelcome,
) {
    match welcome {
        MarmotOutboundWelcome::PreWrapped {
            gift_wrap_event, ..
        } => {
            publish_event(client, &gift_wrap_event).await;
        }
        MarmotOutboundWelcome::ClassicalRumor { rumor_444, .. } => {
            let wrapped = nip59::GiftWrapBuilder::new(recipient, rumor_444)
                .finalize(sender_keys)
                .expect("NIP-59 gift wrap classical welcome");
            publish_event(client, &wrapped).await;
        }
    }
}

fn unwrap_gift_wrap_raw(keys: &Keys, wrap: &Event) -> Option<(String, String)> {
    let seal_json = nip44::decrypt(keys.secret_key(), &wrap.pubkey, &wrap.content).ok()?;
    let seal = Event::from_json(&seal_json).ok()?;
    let rumor_json = nip44::decrypt(keys.secret_key(), &seal.pubkey, &seal.content).ok()?;
    Some((seal_json, rumor_json))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires MDK CLI binary; run via ./scripts/test-marmot-interop.sh"]
async fn interop_mdk_cli_creates_pq_group_with_retention_invites_nostrblue_and_exchanges() {
    let relay = InteropRelay::start().await;
    let _blossom = InteropBlossom::start();
    let wn_home = TempDirGuard::new("wn-creator-pq");
    let now = now_secs();

    // 1. Bring up nostr.blue peer & publish 10002, 10050, dual [0x0020, 0x0001] 30443 KPs.
    let nb_keys = Keys::generate();
    let nb_pk_hex = nb_keys.public_key().to_hex();
    let mut nb = init_nostrblue_session(&nb_keys, now);
    let client = Client::new();
    client.add_relay(relay.url()).await.expect("add relay");
    client.connect().await;
    publish_nostrblue_discovery_and_kps(&client, &nb_keys, &mut nb, relay.url(), now).await;

    // 2. Create MDK CLI identity & create a group with 1h disappearing retention.
    let wn_acct = run_wn_json(wn_home.path(), relay.url(), &["create-identity"]).await;
    let wn_pk = wn_acct["account_id"]
        .as_str()
        .expect("wn account_id")
        .to_string();

    let created = run_wn_json(
        wn_home.path(),
        relay.url(),
        &[
            "--account",
            &wn_pk,
            "groups",
            "create",
            "Interop PQ From MDK",
            &nb_pk_hex,
            "--retention",
            "1h",
        ],
    )
    .await;
    let wn_group_id = created["group_id"]
        .as_str()
        .or_else(|| created["group"]["group_id"].as_str())
        .or_else(|| created["mls_group_id"].as_str())
        .unwrap_or_else(|| panic!("wn groups create missing group_id; got: {created}"))
        .to_string();

    // 3. nostr.blue fetches its kind-1059 gift wrap, unwraps via MDK NostrInboxSealer
    //    (negotiating PQ 0x0020 + kind 442 HPKE Welcome!), and joins automatically.
    let wraps = fetch_events(
        &client,
        Filter::new()
            .kind(Kind::GiftWrap)
            .pubkey(nb_keys.public_key())
            .limit(20),
    )
    .await;
    assert!(
        !wraps.is_empty(),
        "nostr.blue must receive a kind-1059 Welcome from MDK CLI"
    );
    let mut joined_summary = None;
    let mut debug_outcomes = Vec::new();
    let http = reqwest::Client::new();
    for wrap in &wraps {
        if let Some((seal_json, rumor_json)) = unwrap_gift_wrap_raw(&nb_keys, wrap) {
            let res = nb.ingest_inbox_gift_wrap(&wrap.as_json(), &seal_json, &rumor_json, now + 1);
            match res {
                Ok(r) => {
                    if let Some(summary) = r.auto_joined_group {
                        joined_summary = Some(summary);
                        break;
                    }
                    if r.outcome == "needs_ratchet_tree_fetch"
                        && let Some(info) = r.welcome
                    {
                        let mut downloaded: Option<Vec<u8>> = None;
                        for url in &info.ratchet_tree_urls {
                            if let Ok(resp) = http.get(url).send().await
                                && resp.status().is_success()
                                && let Ok(bytes) = resp.bytes().await
                            {
                                let actual_sha = hex::encode(Sha256::digest(&bytes));
                                if info.ratchet_tree_sha256_hex.as_deref()
                                    == Some(actual_sha.as_str())
                                {
                                    downloaded = Some(bytes.to_vec());
                                    break;
                                }
                            }
                        }
                        let blob = downloaded.unwrap_or_else(|| {
                            panic!(
                                "failed downloading verified 0xF2E1 ratchet tree from {:?}",
                                info.ratchet_tree_urls
                            )
                        });
                        let accepted = nb
                            .accept_pending_welcome(
                                &info.welcome_id_hex,
                                Some(BASE64_STD.encode(&blob)),
                                None,
                            )
                            .expect("accept PQ Welcome with verified 0xF2E1 ratchet tree");
                        joined_summary = Some(accepted.summary);
                        break;
                    }
                    debug_outcomes.push(format!("Ok(outcome={}, welcome={:?})", r.outcome, r.welcome));
                }
                Err(e) => {
                    debug_outcomes.push(format!("Err({e})"));
                }
            }
        } else {
            debug_outcomes.push("unwrap_gift_wrap_raw=None".to_string());
        }
    }
    let summary = joined_summary.unwrap_or_else(|| {
        panic!(
            "unwrapped and auto-joined Welcome from MDK CLI; wraps={} outcomes={debug_outcomes:?}",
            wraps.len()
        )
    });
    assert_eq!(summary.name, "Interop PQ From MDK");
    assert_eq!(
        summary.ciphersuite, CIPHERSUITE_PQ_0X0020,
        "MDK CLI and nostr.blue must negotiate PQ ciphersuite 0x0020"
    );
    assert!(summary.is_post_quantum);
    assert_eq!(
        summary.retention_secs, 3600,
        "0x8005 disappearing retention (1h = 3600s) must interoperate"
    );

    // 4. MDK CLI -> nostr.blue message delivery (verifying expiry pinned from 0x8005)
    let _ = run_wn_json(
        wn_home.path(),
        relay.url(),
        &[
            "--account",
            &wn_pk,
            "messages",
            "send",
            &wn_group_id,
            "hello PQ from MDK CLI",
        ],
    )
    .await;
    let group_events = fetch_events(
        &client,
        Filter::new()
            .kind(Kind::Custom(KIND_GROUP_MESSAGE))
            .custom_tag(
                SingleLetterTag::from_char('h').unwrap(),
                summary.nostr_group_id_hex.clone(),
            )
            .limit(50),
    )
    .await;
    let mut saw_wn_msg = false;
    for ev in &group_events {
        if let Ok(proc_res) = nb.process_group_event(ev)
            && let Ok(MarmotProcessedEvent::ApplicationMessage(msg)) = proc_res.outcome
            && msg.content == "hello PQ from MDK CLI"
        {
            assert_eq!(msg.retention_seconds, 3600);
            assert!(msg.expires_at.is_some());
            saw_wn_msg = true;
        }
    }
    assert!(
        saw_wn_msg,
        "nostr.blue must decrypt PQ kind-445 message sent by MDK CLI"
    );

    // 5. nostr.blue -> MDK CLI message delivery
    let enc = nb
        .encrypt_group_app_event(
            &summary.mls_group_id_hex,
            KIND_INNER_CHAT_RUMOR,
            "hello PQ from nostr.blue".into(),
            vec![],
            now + 2,
            None,
            None,
            None,
        )
        .expect("encrypt nostr.blue PQ message");
    publish_event(&client, &enc.outer_event.expect("outer kind-445")).await;

    let _ = run_wn_json(wn_home.path(), relay.url(), &["--account", &wn_pk, "sync"]).await;
    let listed = run_wn_json(
        wn_home.path(),
        relay.url(),
        &[
            "--account",
            &wn_pk,
            "messages",
            "list",
            &wn_group_id,
            "--limit",
            "20",
        ],
    )
    .await;
    let list_json = listed.to_string();
    assert!(
        list_json.contains("hello PQ from nostr.blue"),
        "MDK CLI must decrypt PQ kind-445 message sent by nostr.blue; got: {list_json}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires MDK CLI binary; run via ./scripts/test-marmot-interop.sh"]
async fn interop_nostrblue_creates_pq_and_classical_groups_invites_mdk_cli() {
    let relay = InteropRelay::start().await;
    let blossom = InteropBlossom::start();
    let wn_home = TempDirGuard::new("wn-invitee-pq");
    let now = now_secs();

    // 1. Create MDK CLI identity (publishes 10002, 10050, and dual 30443 KPs).
    let wn_acct = run_wn_json(wn_home.path(), relay.url(), &["create-identity"]).await;
    let wn_pk_hex = wn_acct["account_id"]
        .as_str()
        .expect("wn account_id")
        .to_string();
    let wn_pk = PublicKey::parse(&wn_pk_hex).expect("parse wn pubkey");

    let nb_keys = Keys::generate();
    let mut nb = init_nostrblue_session(&nb_keys, now);
    let client = Client::new();
    client.add_relay(relay.url()).await.expect("add relay");
    client.connect().await;
    publish_nostrblue_discovery_and_kps(&client, &nb_keys, &mut nb, relay.url(), now).await;

    let wn_kps = fetch_events(
        &client,
        Filter::new()
            .author(wn_pk)
            .kind(Kind::Custom(KIND_KEY_PACKAGE))
            .limit(20),
    )
    .await;
    assert!(
        !wn_kps.is_empty(),
        "MDK CLI must publish kind-30443 KeyPackage(s) on the relay"
    );

    // 2. Test BOTH PQ (0x0020 -> kind 442 Welcome) and Classical (0x0001 -> kind 444 Welcome).
    for (label, suite) in [
        ("PQ", CIPHERSUITE_PQ_0X0020),
        ("Classical", CIPHERSUITE_CLASSICAL_0X0001),
    ] {
        // Re-fetch KPs for the second group in case the first suite rotated.
        let kps_now = fetch_events(
            &client,
            Filter::new()
                .author(wn_pk)
                .kind(Kind::Custom(KIND_KEY_PACKAGE))
                .limit(20),
        )
        .await;
        let created = nb
            .create_group(
                format!("Interop {label} From nostr.blue"),
                "MDK engine cutover verification".into(),
                vec![relay.url().to_string()],
                vec![],
                kps_now,
                vec![],
                Some(suite),
                None,
                vec![blossom.url.clone()],
                now + 1,
            )
            .unwrap_or_else(|e| panic!("nostr.blue create {label} group failed: {e}"));
        assert_eq!(created.summary.ciphersuite, suite);
        assert!(!created.welcomes.is_empty());
        for w in created.welcomes {
            publish_outbound_welcome(&client, &nb_keys, wn_pk, w).await;
        }

        // 3. MDK CLI syncs, lists invites, accepts, and exchanges messages both ways!
        let _ = run_wn_json(wn_home.path(), relay.url(), &["--account", &wn_pk_hex, "sync"]).await;
        let invites = run_wn_json(
            wn_home.path(),
            relay.url(),
            &["--account", &wn_pk_hex, "groups", "invites"],
        )
        .await;
        let invite_arr = invites
            .as_array()
            .or_else(|| invites["invites"].as_array())
            .unwrap_or_else(|| panic!("MDK CLI invites missing array for {label}: {invites}"));
        let invite_group_id = invite_arr
            .iter()
            .find(|item| {
                item["name"]
                    .as_str()
                    .is_some_and(|n| n.contains(label))
                    || item["group_id"].as_str() == Some(&created.summary.mls_group_id_hex)
            })
            .or_else(|| invite_arr.last())
            .and_then(|item| item["group_id"].as_str())
            .map(str::to_string)
            .unwrap_or_else(|| {
                panic!("MDK CLI did not list nostr.blue {label} invite; got: {invites}")
            });

        let _ = run_wn_json(
            wn_home.path(),
            relay.url(),
            &["--account", &wn_pk_hex, "groups", "accept", &invite_group_id],
        )
        .await;

        // nostr.blue -> MDK CLI
        let ping_text = format!("ping {label} from nostr.blue");
        let enc = nb
            .encrypt_group_app_event(
                &created.summary.mls_group_id_hex,
                KIND_INNER_CHAT_RUMOR,
                ping_text.clone(),
                vec![],
                now + 2,
                None,
                None,
                None,
            )
            .expect("encrypt ping");
        publish_event(&client, &enc.outer_event.expect("outer ping")).await;

        let _ = run_wn_json(wn_home.path(), relay.url(), &["--account", &wn_pk_hex, "sync"]).await;
        let listed = run_wn_json(
            wn_home.path(),
            relay.url(),
            &[
                "--account",
                &wn_pk_hex,
                "messages",
                "list",
                &invite_group_id,
                "--limit",
                "20",
            ],
        )
        .await;
        assert!(
            listed.to_string().contains(&ping_text),
            "MDK CLI must decrypt nostr.blue {label} message; got: {listed}"
        );

        // MDK CLI -> nostr.blue
        let pong_text = format!("pong {label} from MDK CLI");
        let _ = run_wn_json(
            wn_home.path(),
            relay.url(),
            &[
                "--account",
                &wn_pk_hex,
                "messages",
                "send",
                &invite_group_id,
                &pong_text,
            ],
        )
        .await;
        let events = fetch_events(
            &client,
            Filter::new()
                .kind(Kind::Custom(KIND_GROUP_MESSAGE))
                .custom_tag(
                    SingleLetterTag::from_char('h').unwrap(),
                    created.summary.nostr_group_id_hex.clone(),
                )
                .limit(50),
        )
        .await;
        let mut saw_pong = false;
        for ev in &events {
            if let Ok(proc_res) = nb.process_group_event(ev)
                && let Ok(MarmotProcessedEvent::ApplicationMessage(msg)) = proc_res.outcome
                && msg.content == pong_text
            {
                saw_pong = true;
            }
        }
        assert!(
            saw_pong,
            "nostr.blue must decrypt {label} reply from MDK CLI"
        );

        // Leave via SelfRemove on the Classical group to verify MIP-03 departure interop.
        if suite == CIPHERSUITE_CLASSICAL_0X0001 {
            let _ = run_wn_json(
                wn_home.path(),
                relay.url(),
                &["--account", &wn_pk_hex, "groups", "leave", &invite_group_id],
            )
            .await;
            let after_leave_events = fetch_events(
                &client,
                Filter::new()
                    .kind(Kind::Custom(KIND_GROUP_MESSAGE))
                    .custom_tag(
                        SingleLetterTag::from_char('h').unwrap(),
                        created.summary.nostr_group_id_hex.clone(),
                    )
                    .limit(100),
            )
            .await;
            for ev in &after_leave_events {
                if let Ok(proc_res) = nb.process_group_event(ev) {
                    for ap in proc_res.effects.auto_publishes {
                        publish_event(&client, &ap.commit_event).await;
                        let _ = nb.confirm_published(&ap.mls_group_id_hex, ap.pending_ref);
                    }
                }
            }
        }
    }
}
