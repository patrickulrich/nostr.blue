use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use tokio::sync::oneshot;

struct WaiterEntry {
    sender: oneshot::Sender<mostro_core::prelude::Message>,
}

type WaiterMap = HashMap<String, WaiterEntry>;

/// Process-local oneshot waiter registry.
///
/// Waiters wake callers via `oneshot::Sender` (not UI reactivity), so a plain
/// `OnceLock<Mutex<HashMap<...>>>` avoids storing a `HashMap` inside a
/// `GlobalSignal` and avoids triggering reactive re-renders on every action.
static WAITERS: OnceLock<Mutex<WaiterMap>> = OnceLock::new();

fn waiters() -> &'static Mutex<WaiterMap> {
    WAITERS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn register_waiter(
    order_id: String,
    request_id: u64,
) -> oneshot::Receiver<mostro_core::prelude::Message> {
    let (tx, rx) = oneshot::channel();
    let key = format!("{order_id}:{request_id}");
    waiters()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, WaiterEntry { sender: tx });
    rx
}

pub fn try_satisfy_waiter(
    order_id: &str,
    request_id: Option<u64>,
    message: mostro_core::prelude::Message,
) -> bool {
    let Some(rid) = request_id else {
        return false;
    };
    let key = format!("{order_id}:{rid}");
    let entry = waiters()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&key);
    if let Some(entry) = entry {
        let _ = entry.sender.send(message);
        return true;
    }
    false
}

pub fn prune_waiters_for_order(order_id: &str) {
    let prefix = format!("{order_id}:");
    waiters()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|k, _| !k.starts_with(&prefix));
}

/// Remove a single waiter entry by `(order_id, request_id)`.
pub fn prune_waiter(order_id: &str, request_id: u64) {
    let key = format!("{order_id}:{request_id}");
    waiters()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&key);
}

/// Clear all pending waiters (called on logout / account reset).
pub fn clear_all() {
    waiters()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}
