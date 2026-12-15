use super::commands::{NdbEvent, NdbRequest, NoteData, ProfileData};
use crate::stores::ndb::get_ndb;
use nostrdb::{NoteKey, Transaction};
use std::collections::HashMap;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Condvar, LazyLock, Mutex, OnceLock};
use std::time::Duration;

static CMD_CHANNEL: OnceLock<Sender<NdbRequest>> = OnceLock::new();
static WAKE_RX_SLOT: LazyLock<(Mutex<(Option<Receiver<()>>, bool)>, Condvar)> =
    LazyLock::new(|| (Mutex::new((None, false)), Condvar::new()));

/// The worker's own wake channel. Everything that needs the worker's
/// attention lands here — [`send_request`] pokes it after enqueueing, and
/// the bridge thread forwards each ingestion wake onto it — so the worker
/// blocks on ONE channel instead of polling two every 50 ms.
static WORKER_WAKE_TX: OnceLock<Sender<WorkerWake>> = OnceLock::new();

/// Why the worker was woken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkerWake {
    /// A request was enqueued on `CMD_CHANNEL`.
    Request,
    /// nostrdb ingested a note matching a subscription.
    Ingest,
}

/// How the worker leaves a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flow {
    Continue,
    Shutdown,
}

/// Timeout of the worker's blocking wait once the database is open. Only a
/// long safety net (60s): requests and ingests arrive as immediate pokes on
/// `WORKER_WAKE_TX` so an idle native client sleeps with near-zero wakeups
/// instead of waking 20×/s.
const WORKER_HEARTBEAT: Duration = Duration::from_secs(60);
/// Cadence of the pre-init wait for the database to be opened (also woken
/// immediately via `WORKER_WAKE_TX` when `set_wake_receiver` runs).
const INIT_POLL: Duration = Duration::from_millis(500);

static NDB_EVENT_CHANNELS: OnceLock<(
    tokio::sync::mpsc::UnboundedSender<NdbEvent>,
    Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<NdbEvent>>>,
)> = OnceLock::new();

pub fn set_wake_receiver(rx: Receiver<()>) {
    let (lock, cvar) = &*WAKE_RX_SLOT;
    {
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.1 {
            guard.0 = Some(rx);
            guard.1 = true;
        }
    }
    cvar.notify_all();
    if let Some(tx) = WORKER_WAKE_TX.get() {
        let _ = tx.send(WorkerWake::Request);
    }
}

pub fn ndb_event_sender() -> Option<&'static tokio::sync::mpsc::UnboundedSender<NdbEvent>> {
    NDB_EVENT_CHANNELS.get().map(|(tx, _)| tx)
}

pub fn take_event_receiver() -> Option<tokio::sync::mpsc::UnboundedReceiver<NdbEvent>> {
    NDB_EVENT_CHANNELS
        .get()
        .and_then(|(_, rx_mutex)| rx_mutex.lock().unwrap_or_else(|e| e.into_inner()).take())
}

pub fn start_ndb_worker() -> Result<(), String> {
    // Idempotent: a second start would leave the first worker owning the
    // registered channels while a second thread spun on its own (unreachable)
    // ones for the life of the process.
    if CMD_CHANNEL.get().is_some() {
        return Ok(());
    }
    let (cmd_tx, cmd_rx): (Sender<NdbRequest>, Receiver<NdbRequest>) =
        std::sync::mpsc::channel();
    let _ = CMD_CHANNEL.set(cmd_tx);

    let (wake_tx, wake_rx): (Sender<WorkerWake>, Receiver<WorkerWake>) =
        std::sync::mpsc::channel();
    let _ = WORKER_WAKE_TX.set(wake_tx);

    let (event_tx, event_rx) = tokio::sync::mpsc::unbounded_channel();
    let _ = NDB_EVENT_CHANNELS.set((event_tx, Mutex::new(Some(event_rx))));

    std::thread::Builder::new()
        .name("nostrdb-worker".into())
        .spawn(move || worker_loop(cmd_rx, wake_rx))
        .map_err(|e| format!("Failed to spawn nostrdb worker: {}", e))?;
    std::thread::Builder::new()
        .name("nostrdb-worker-wake".into())
        .spawn(bridge_ingestion_wakes)
        .map_err(|e| format!("Failed to spawn nostrdb worker wake bridge: {}", e))?;

    log::info!("NdbWorker started on dedicated thread");
    Ok(())
}

/// Forward the ingestion wake channel (registered by [`set_wake_receiver`]
/// when the database is opened) onto the worker's wake channel, so an
/// ingest interrupts the worker's blocking wait instead of being polled
/// for. Blocks on `recv` — no polling — for the life of the database.
fn bridge_ingestion_wakes() {
    // Wait on Condvar (zero polling) until `set_wake_receiver` installs the
    // channel from `open_shared_database`.
    let (lock, cvar) = &*WAKE_RX_SLOT;
    let rx = {
        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        while !guard.1 {
            guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
        match guard.0.take() {
            Some(rx) => rx,
            None => return,
        }
    };
    while rx.recv().is_ok() {
        if let Some(tx) = WORKER_WAKE_TX.get() {
            let _ = tx.send(WorkerWake::Ingest);
        }
    }
    // Sender dropped: the database is gone.
}

pub fn stop_ndb_worker() {
    if let Some(tx) = CMD_CHANNEL.get() {
        let _ = tx.send(NdbRequest::Shutdown);
        if let Some(wake) = WORKER_WAKE_TX.get() {
            let _ = wake.send(WorkerWake::Request);
        }
    }
}

pub fn send_request(req: NdbRequest) -> Result<(), String> {
    let tx = CMD_CHANNEL.get().ok_or("NdbWorker not running")?;
    tx.send(req).map_err(|e| format!("NdbWorker send failed: {}", e))?;
    // Handle the request now rather than on the next heartbeat.
    if let Some(wake) = WORKER_WAKE_TX.get() {
        let _ = wake.send(WorkerWake::Request);
    }
    Ok(())
}

fn parse_filters(jsons: &[String]) -> Vec<nostrdb::Filter> {
    jsons
        .iter()
        .filter_map(|j| nostrdb::Filter::from_json(j).ok())
        .collect()
}

/// One blocking turn of the worker loop, split out so the wake and drain
/// semantics are testable without threads or the database:
///
/// 1. block on the wake channel for at most `heartbeat`;
/// 2. fold every further pending poke into this turn — a burst of ingests
///    or requests costs one wake-up, not one per message;
/// 3. drain every queued request through `handle` (`Shutdown` ends the
///    drain: the worker is going down);
/// 4. report whether an ingest asks for a subscription poll.
fn wait_one_turn(
    wake_rx: &Receiver<WorkerWake>,
    cmd_rx: &Receiver<NdbRequest>,
    heartbeat: Duration,
    mut handle: impl FnMut(NdbRequest) -> Flow,
) -> (Flow, bool) {
    let mut poll_subscriptions = match wake_rx.recv_timeout(heartbeat) {
        Ok(WorkerWake::Ingest) => true,
        Ok(WorkerWake::Request) => false,
        Err(RecvTimeoutError::Timeout) => false,
        Err(RecvTimeoutError::Disconnected) => return (Flow::Shutdown, false),
    };
    while let Ok(wake) = wake_rx.try_recv() {
        poll_subscriptions |= wake == WorkerWake::Ingest;
    }
    loop {
        match cmd_rx.try_recv() {
            Ok(req) => {
                if handle(req) == Flow::Shutdown {
                    return (Flow::Shutdown, false);
                }
            }
            Err(TryRecvError::Empty) => return (Flow::Continue, poll_subscriptions),
            Err(TryRecvError::Disconnected) => return (Flow::Shutdown, false),
        }
    }
}

fn worker_loop(cmd_rx: Receiver<NdbRequest>, wake_rx: Receiver<WorkerWake>) {
    let mut subscriptions: HashMap<String, nostrdb::Subscription> = HashMap::new();
    let mut initialized = false;

    loop {
        if !initialized {
            if get_ndb().is_some() {
                initialized = true;
            } else {
                // Nothing to run before the database is open; pokes that
                // arrive meanwhile stay queued in the channel.
                let _ = wake_rx.recv_timeout(INIT_POLL);
                continue;
            }
        }

        let (flow, poll_subscriptions) = wait_one_turn(&wake_rx, &cmd_rx, WORKER_HEARTBEAT, |req| {
            handle_request(req, &mut subscriptions)
        });
        if flow == Flow::Shutdown {
            log::info!("NdbWorker shutting down");
            return;
        }
        if poll_subscriptions {
            poll_all_subscriptions(&subscriptions);
        }
    }
}

/// Run one request. Every reply is a oneshot, so a dropped receiver (the
/// caller went away) is a harmless `send` error.
fn handle_request(
    req: NdbRequest,
    subscriptions: &mut HashMap<String, nostrdb::Subscription>,
) -> Flow {
    match req {
        NdbRequest::Shutdown => return Flow::Shutdown,
        NdbRequest::QueryNoteKeys {
            filter_jsons,
            limit,
            reply,
        } => {
            let filters = parse_filters(&filter_jsons);
            let _ = reply.send(query_note_keys_sync(&filters, limit));
        }
        NdbRequest::GetNoteData { key, reply } => {
            let _ = reply.send(get_note_data_by_key_sync(key));
        }
        NdbRequest::GetNoteDataById { id, reply } => {
            let _ = reply.send(get_note_data_by_id_sync(&id));
        }
        NdbRequest::GetProfile { pubkey, reply } => {
            let _ = reply.send(get_profile_sync(&pubkey));
        }
        NdbRequest::Subscribe {
            key,
            filter_jsons,
            reply,
        } => {
            let filters = parse_filters(&filter_jsons);
            let result = subscribe_sync(&key, &filters, subscriptions);
            let _ = reply.send(result);
        }
        NdbRequest::Unsubscribe { key } => {
            if let Some(sub) = subscriptions.remove(&key)
                && let Some(ndb) = get_ndb() {
                    let mut ndb_inner = (*ndb).clone();
                    let _ = ndb_inner.unsubscribe(sub);
                }
        }
    }
    Flow::Continue
}

fn query_note_keys_sync(
    filters: &[nostrdb::Filter],
    limit: i32,
) -> Result<Vec<(NoteKey, u64)>, String> {
    let ndb = get_ndb().ok_or("NDB not initialized")?;
    let txn = Transaction::new(ndb).map_err(|e| format!("Transaction: {}", e))?;
    let results = ndb
        .query(&txn, filters, limit)
        .map_err(|e| format!("Query: {}", e))?;
    Ok(results
        .into_iter()
        .map(|r| (r.note_key, r.note.created_at()))
        .collect())
}

fn get_note_data_by_key_sync(key: NoteKey) -> Result<NoteData, String> {
    let ndb = get_ndb().ok_or("NDB not initialized")?;
    let txn = Transaction::new(ndb).map_err(|e| format!("Transaction: {}", e))?;
    let note = ndb
        .get_note_by_key(&txn, key)
        .map_err(|e| format!("Get note: {}", e))?;
    Ok(note_to_note_data(&note))
}

fn get_note_data_by_id_sync(id: &[u8; 32]) -> Result<Option<NoteData>, String> {
    let ndb = get_ndb().ok_or("NDB not initialized")?;
    let txn = Transaction::new(ndb).map_err(|e| format!("Transaction: {}", e))?;
    let result = match ndb.get_note_by_id(&txn, id) {
        Ok(note) => Ok(Some(note_to_note_data(&note))),
        Err(_) => Ok(None),
    };
    drop(txn);
    result
}

fn get_profile_sync(pubkey: &[u8; 32]) -> Result<Option<ProfileData>, String> {
    let ndb = get_ndb().ok_or("NDB not initialized")?;
    let txn = Transaction::new(ndb).map_err(|e| format!("Transaction: {}", e))?;
    match ndb.get_profile_by_pubkey(&txn, pubkey) {
        Ok(record) => {
            let profile = record.record().profile();
            let data = ProfileData {
                name: profile.and_then(|p| p.name().map(|s| s.to_string())),
                display_name: profile.and_then(|p| p.display_name().map(|s| s.to_string())),
                about: profile.and_then(|p| p.about().map(|s| s.to_string())),
                picture: profile.and_then(|p| p.picture().map(|s| s.to_string())),
                banner: profile.and_then(|p| p.banner().map(|s| s.to_string())),
                nip05: profile.and_then(|p| p.nip05().map(|s| s.to_string())),
                website: profile.and_then(|p| p.website().map(|s| s.to_string())),
                lud16: profile.and_then(|p| p.lud16().map(|s| s.to_string())),
            };
            drop(txn);
            Ok(Some(data))
        }
        Err(_) => Ok(None),
    }
}

fn subscribe_sync(
    key: &str,
    filters: &[nostrdb::Filter],
    subscriptions: &mut HashMap<String, nostrdb::Subscription>,
) -> Result<(), String> {
    let ndb = get_ndb().ok_or("NDB not initialized")?;
    if subscriptions.contains_key(key) {
        return Ok(());
    }
    let sub = ndb
        .subscribe(filters)
        .map_err(|e| format!("Subscribe: {}", e))?;
    subscriptions.insert(key.to_string(), sub);
    Ok(())
}

fn poll_all_subscriptions(subscriptions: &HashMap<String, nostrdb::Subscription>) {
    let ndb = match get_ndb() {
        Some(n) => n,
        None => return,
    };
    let sender = match ndb_event_sender() {
        Some(s) => s,
        None => return,
    };

    for (key, sub) in subscriptions {
        let new_keys = ndb.poll_for_notes(*sub, 500);
        if !new_keys.is_empty() {
            let new_notes: Vec<NoteData> = match Transaction::new(ndb) {
                Ok(txn) => new_keys
                    .iter()
                    .filter_map(|k| ndb.get_note_by_key(&txn, *k).ok())
                    .map(|note| note_to_note_data(&note))
                    .collect(),
                Err(_) => Vec::new(),
            };
            if !new_notes.is_empty() {
                let _ = sender.send(NdbEvent::SubscriptionUpdated {
                    key: key.clone(),
                    new_notes,
                });
            }
        }
    }
}

fn note_to_note_data(note: &nostrdb::Note) -> NoteData {
    NoteData {
        id: *note.id(),
        pubkey: *note.pubkey(),
        kind: note.kind() as u16,
        content: note.content().to_string(),
        created_at: note.created_at(),
        tags: extract_tags(note),
        sig: note.sig().to_vec(),
    }
}

fn extract_tags(note: &nostrdb::Note) -> Vec<Vec<String>> {
    let tags = note.tags();
    let mut result = Vec::with_capacity(tags.count() as usize);
    for tag in tags.iter() {
        let mut tag_vec = Vec::with_capacity(tag.count() as usize);
        for i in 0..tag.count() {
            if let Some(s) = tag.get_str(i) {
                tag_vec.push(s.to_string());
            } else if let Some(id) = tag.get_id(i) {
                tag_vec.push(hex::encode(id));
            }
        }
        result.push(tag_vec);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channels() -> (Sender<WorkerWake>, Receiver<WorkerWake>, Sender<NdbRequest>, Receiver<NdbRequest>) {
        let (wake_tx, wake_rx) = std::sync::mpsc::channel();
        let (cmd_tx, cmd_rx) = std::sync::mpsc::channel();
        (wake_tx, wake_rx, cmd_tx, cmd_rx)
    }

    /// Records the keys of the `Unsubscribe` requests it handles. `Shutdown`
    /// maps to `Flow::Shutdown` exactly as `handle_request` does.
    fn recorder(handled: &mut Vec<String>) -> impl FnMut(NdbRequest) -> Flow + '_ {
        move |req| match req {
            NdbRequest::Unsubscribe { key } => {
                handled.push(key);
                Flow::Continue
            }
            NdbRequest::Shutdown => Flow::Shutdown,
            _ => Flow::Continue,
        }
    }

    fn unsubscribe(key: &str) -> NdbRequest {
        NdbRequest::Unsubscribe { key: key.to_string() }
    }

    /// A request is handled the moment it pokes the worker — not on the
    /// next heartbeat — and a request never triggers a subscription poll.
    #[test]
    fn a_request_poke_is_handled_immediately_and_never_polls() {
        let (wake_tx, wake_rx, cmd_tx, cmd_rx) = channels();
        cmd_tx.send(unsubscribe("a")).unwrap();
        wake_tx.send(WorkerWake::Request).unwrap();
        let mut handled = Vec::new();
        let started = std::time::Instant::now();
        let (flow, poll) = wait_one_turn(&wake_rx, &cmd_rx, Duration::from_secs(60), recorder(&mut handled));
        assert_eq!((flow, poll), (Flow::Continue, false));
        assert_eq!(handled, vec!["a".to_string()]);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "woke on the poke, not the heartbeat"
        );
    }

    /// A burst of ingests plus requests is one wake-up: one poll flag, every
    /// request handled, and the next turn finds nothing left over.
    #[test]
    fn a_burst_folds_into_one_turn() {
        let (wake_tx, wake_rx, cmd_tx, cmd_rx) = channels();
        for key in ["a", "b"] {
            cmd_tx.send(unsubscribe(key)).unwrap();
        }
        for _ in 0..5 {
            wake_tx.send(WorkerWake::Ingest).unwrap();
        }
        wake_tx.send(WorkerWake::Request).unwrap();
        let mut handled = Vec::new();
        let (flow, poll) = wait_one_turn(&wake_rx, &cmd_rx, Duration::from_secs(60), recorder(&mut handled));
        assert_eq!((flow, poll), (Flow::Continue, true), "ingests poll, once per burst");
        assert_eq!(handled, vec!["a".to_string(), "b".to_string()]);
        // Everything was consumed: the next turn only times out.
        let mut handled = Vec::new();
        let (flow, poll) = wait_one_turn(&wake_rx, &cmd_rx, Duration::from_millis(20), recorder(&mut handled));
        assert_eq!((flow, poll), (Flow::Continue, false));
        assert!(handled.is_empty());
    }

    /// `Shutdown` ends the drain at once; requests behind it are not run.
    #[test]
    fn shutdown_ends_the_drain() {
        let (wake_tx, wake_rx, cmd_tx, cmd_rx) = channels();
        cmd_tx.send(unsubscribe("before")).unwrap();
        cmd_tx.send(NdbRequest::Shutdown).unwrap();
        cmd_tx.send(unsubscribe("after")).unwrap();
        wake_tx.send(WorkerWake::Request).unwrap();
        let mut handled = Vec::new();
        let (flow, poll) = wait_one_turn(&wake_rx, &cmd_rx, Duration::from_secs(60), recorder(&mut handled));
        assert_eq!((flow, poll), (Flow::Shutdown, false));
        assert_eq!(handled, vec!["before".to_string()]);
    }

    /// A request arriving without a poke is still picked up — on the
    /// heartbeat — so a lost poke can never strand it.
    #[test]
    fn an_unpoked_request_is_caught_by_the_heartbeat() {
        let (_wake_tx, wake_rx, cmd_tx, cmd_rx) = channels();
        cmd_tx.send(unsubscribe("quiet")).unwrap();
        let mut handled = Vec::new();
        let (flow, poll) = wait_one_turn(&wake_rx, &cmd_rx, Duration::from_millis(20), recorder(&mut handled));
        assert_eq!((flow, poll), (Flow::Continue, false));
        assert_eq!(handled, vec!["quiet".to_string()]);
    }

    /// An idle turn costs exactly one heartbeat timeout and does nothing.
    #[test]
    fn an_idle_turn_times_out_quietly() {
        let (_wake_tx, wake_rx, _cmd_tx, cmd_rx) = channels();
        let mut handled = Vec::new();
        let started = std::time::Instant::now();
        let (flow, poll) = wait_one_turn(&wake_rx, &cmd_rx, Duration::from_millis(20), recorder(&mut handled));
        assert_eq!((flow, poll), (Flow::Continue, false));
        assert!(handled.is_empty());
        assert!(started.elapsed() >= Duration::from_millis(20));
    }

    /// A disconnected request channel (the caller side is gone) ends the
    /// worker instead of spinning on an empty channel.
    #[test]
    fn a_disconnected_command_channel_shuts_the_worker_down() {
        let (wake_tx, wake_rx, cmd_tx, cmd_rx) = channels();
        drop(cmd_tx);
        wake_tx.send(WorkerWake::Request).unwrap();
        let mut handled = Vec::new();
        let (flow, _) = wait_one_turn(&wake_rx, &cmd_rx, Duration::from_secs(60), recorder(&mut handled));
        assert_eq!(flow, Flow::Shutdown);
    }
}
