//! Android incoming deep-link (`nostr:`, `https://nostr.blue`) and share target
//! (`ACTION_SEND`, `ACTION_SEND_MULTIPLE`) JNI bridge.
//!
//! `IncomingIntentBridge.kt` stages shared `content://` files into app-private
//! `cacheDir/incoming_share/<batchId>/` on an I/O thread and pushes compact JSON
//! metadata via JNI. Monotonic sequence deduplication guarantees cold-start
//! `takePending*()` drains and live `notify*()` pushes never double-deliver.

use jni::objects::{JString, JValue};
use jni::sys::jlong;
use serde::Deserialize;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use tokio::sync::Notify;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AndroidSharedFileMeta {
    pub id: String,
    #[serde(default)]
    pub path: String,
    pub name: String,
    pub mime_type: String,
    #[serde(default)]
    pub size_bytes: u64,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AndroidIncomingShareBatch {
    #[serde(default)]
    pub seq: u64,
    pub batch_id: String,
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub files: Vec<AndroidSharedFileMeta>,
}

#[derive(Debug, Deserialize)]
struct PendingDeepLinkEnvelope {
    seq: u64,
    uri: String,
}

static DEEP_LINK_QUEUE: LazyLock<Mutex<VecDeque<String>>> =
    LazyLock::new(|| Mutex::new(VecDeque::new()));
static DEEP_LINK_NOTIFY: LazyLock<Notify> = LazyLock::new(Notify::new);
static LAST_DEEP_LINK_SEQ: AtomicU64 = AtomicU64::new(0);

static SHARE_QUEUE: LazyLock<Mutex<VecDeque<AndroidIncomingShareBatch>>> =
    LazyLock::new(|| Mutex::new(VecDeque::new()));
static SHARE_NOTIFY: LazyLock<Notify> = LazyLock::new(Notify::new);
static LAST_SHARE_SEQ: AtomicU64 = AtomicU64::new(0);

fn record_seq_if_newer(counter: &AtomicU64, seq: u64) -> bool {
    if seq == 0 {
        return true;
    }
    let mut current = counter.load(Ordering::SeqCst);
    loop {
        if seq <= current {
            return false;
        }
        match counter.compare_exchange(current, seq, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => return true,
            Err(observed) => current = observed,
        }
    }
}

fn push_deep_link(seq: u64, uri: String) {
    let trimmed = uri.trim();
    if trimmed.is_empty() || !record_seq_if_newer(&LAST_DEEP_LINK_SEQ, seq) {
        return;
    }
    if let Ok(mut q) = DEEP_LINK_QUEUE.lock() {
        q.push_back(trimmed.to_string());
    }
    DEEP_LINK_NOTIFY.notify_waiters();
}

fn push_incoming_share_json(seq: u64, raw_json: &str) {
    let Ok(mut batch) = serde_json::from_str::<AndroidIncomingShareBatch>(raw_json) else {
        log::warn!("Ignored malformed Android incoming share JSON payload");
        return;
    };
    let effective_seq = if seq > 0 { seq } else { batch.seq };
    batch.seq = effective_seq;
    if !record_seq_if_newer(&LAST_SHARE_SEQ, effective_seq) {
        return;
    }
    if let Ok(mut q) = SHARE_QUEUE.lock() {
        q.push_back(batch);
    }
    SHARE_NOTIFY.notify_waiters();
}

/// Drain any queued or cold-start deep-link URI captured in `MainActivity.onCreate`.
pub fn take_pending_deep_link() -> Option<String> {
    if let Ok(mut q) = DEEP_LINK_QUEUE.lock()
        && let Some(uri) = q.pop_front()
    {
        return Some(uri);
    }

    let jni_res = crate::android_jni::with_attached_env(|env, context| {
        let cls = crate::android_jni::find_app_class(
            env,
            context,
            crate::android_jni::MAIN_ACTIVITY_CLASS,
        )
        .ok_or_else(|| "MainActivity class not found".to_string())?;
        let obj = env
            .call_static_method(cls, "takePendingDeepLink", "()Ljava/lang/String;", &[])
            .map_err(|e| crate::android_jni::jni_err(env, e))?
            .l()
            .map_err(|e| crate::android_jni::jni_err(env, e))?;
        if obj.is_null() {
            return Ok(None);
        }
        let jstr = JString::from(obj);
        let raw: String = env
            .get_string(&jstr)
            .map_err(|e| crate::android_jni::jni_err(env, e))?
            .into();
        Ok(Some(raw))
    });

    if let Ok(Some(json_str)) = jni_res
        && let Ok(env) = serde_json::from_str::<PendingDeepLinkEnvelope>(&json_str)
        && record_seq_if_newer(&LAST_DEEP_LINK_SEQ, env.seq)
    {
        let trimmed = env.uri.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

/// Register a `Notify::notified()` waiter BEFORE checking `queue` so a
/// `notify_waiters()` call arriving between the queue check and `.await`
/// cannot be lost.
async fn wait_on_queue<T>(queue: &Mutex<VecDeque<T>>, notify: &Notify) -> T {
    loop {
        let mut notified = std::pin::pin!(notify.notified());
        notified.as_mut().enable();
        if let Ok(mut q) = queue.lock()
            && let Some(item) = q.pop_front()
        {
            return item;
        }
        notified.await;
    }
}

/// Suspend asynchronously until the next Android deep-link URI arrives.
pub async fn wait_for_deep_link() -> String {
    wait_on_queue(&DEEP_LINK_QUEUE, &DEEP_LINK_NOTIFY).await
}

/// Drain any queued or cold-start incoming share batch captured in `MainActivity.onCreate`.
pub fn take_pending_incoming_share() -> Option<AndroidIncomingShareBatch> {
    if let Ok(mut q) = SHARE_QUEUE.lock()
        && let Some(batch) = q.pop_front()
    {
        return Some(batch);
    }

    let jni_res = crate::android_jni::with_attached_env(|env, context| {
        let cls = crate::android_jni::find_app_class(
            env,
            context,
            crate::android_jni::MAIN_ACTIVITY_CLASS,
        )
        .ok_or_else(|| "MainActivity class not found".to_string())?;
        let obj = env
            .call_static_method(cls, "takePendingIncomingShare", "()Ljava/lang/String;", &[])
            .map_err(|e| crate::android_jni::jni_err(env, e))?
            .l()
            .map_err(|e| crate::android_jni::jni_err(env, e))?;
        if obj.is_null() {
            return Ok(None);
        }
        let jstr = JString::from(obj);
        let raw: String = env
            .get_string(&jstr)
            .map_err(|e| crate::android_jni::jni_err(env, e))?
            .into();
        Ok(Some(raw))
    });

    if let Ok(Some(json_str)) = jni_res
        && let Ok(batch) = serde_json::from_str::<AndroidIncomingShareBatch>(&json_str)
        && record_seq_if_newer(&LAST_SHARE_SEQ, batch.seq)
    {
        return Some(batch);
    }
    None
}

/// Suspend asynchronously until the next Android incoming share batch arrives.
pub async fn wait_for_incoming_share() -> AndroidIncomingShareBatch {
    wait_on_queue(&SHARE_QUEUE, &SHARE_NOTIFY).await
}

fn cache_dir_path() -> Result<PathBuf, String> {
    crate::android_jni::with_attached_env(|env, context| {
        let cls = crate::android_jni::find_app_class(
            env,
            context,
            crate::android_jni::MAIN_ACTIVITY_CLASS,
        )
        .ok_or_else(|| "MainActivity class not found".to_string())?;
        let obj = env
            .call_static_method(
                cls,
                "getCacheDirPath",
                "(Landroid/content/Context;)Ljava/lang/String;",
                &[JValue::Object(context)],
            )
            .map_err(|e| crate::android_jni::jni_err(env, e))?
            .l()
            .map_err(|e| crate::android_jni::jni_err(env, e))?;
        if obj.is_null() {
            return Err("getCacheDirPath returned null".to_string());
        }
        let jstr = JString::from(obj);
        let path: String = env
            .get_string(&jstr)
            .map_err(|e| crate::android_jni::jni_err(env, e))?
            .into();
        Ok(PathBuf::from(path))
    })
}

/// Read bytes of a staged shared file after verifying its canonical path lives
/// strictly inside `<cacheDir>/incoming_share/`.
pub async fn read_staged_share_file(path: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    if path.trim().is_empty() {
        return Err("Empty staged file path".to_string());
    }
    let cache_root = cache_dir_path()?;
    let allowed_root = std::fs::canonicalize(cache_root.join("incoming_share"))
        .map_err(|e| format!("Share cache unavailable: {e}"))?;
    let target = std::fs::canonicalize(Path::new(path))
        .map_err(|e| format!("Shared file no longer available: {e}"))?;
    if !target.starts_with(&allowed_root) {
        return Err("Blocked read outside incoming share cache directory".to_string());
    }

    let meta = tokio::fs::metadata(&target)
        .await
        .map_err(|e| format!("Could not stat shared file: {e}"))?;
    if !meta.is_file() {
        return Err("Shared target is not a regular file".to_string());
    }
    if meta.len() > max_bytes as u64 {
        return Err(format!(
            "File exceeds {} MB limit",
            max_bytes / (1024 * 1024)
        ));
    }

    let bytes = tokio::fs::read(&target)
        .await
        .map_err(|e| format!("Failed to read shared file: {e}"))?;
    if bytes.len() > max_bytes {
        return Err(format!(
            "File exceeds {} MB limit",
            max_bytes / (1024 * 1024)
        ));
    }
    Ok(bytes)
}

/// Delete a staged incoming share batch directory from Android `cacheDir`.
pub fn cleanup_staged_share_batch(batch_id: &str) {
    let trimmed = batch_id.trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return;
    }
    let _ = crate::android_jni::with_attached_env(|env, context| {
        let cls = crate::android_jni::find_app_class(
            env,
            context,
            crate::android_jni::MAIN_ACTIVITY_CLASS,
        )
        .ok_or_else(|| "MainActivity class not found".to_string())?;
        let j_batch = env
            .new_string(trimmed)
            .map_err(|e| crate::android_jni::jni_err(env, e))?;
        env.call_static_method(
            cls,
            "cleanupIncomingShareBatch",
            "(Landroid/content/Context;Ljava/lang/String;)V",
            &[JValue::Object(context), JValue::Object(&j_batch)],
        )
        .map_err(|e| crate::android_jni::jni_err(env, e))?;
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_dioxus_main_MainActivity_notifyIncomingDeepLink(
    mut env: jni::JNIEnv,
    _class: jni::objects::JClass,
    seq: jlong,
    uri: JString,
) {
    if uri.is_null() {
        return;
    }
    if let Ok(raw) = env.get_string(&uri) {
        let s: String = raw.into();
        push_deep_link(seq.max(0) as u64, s);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_dioxus_main_MainActivity_notifyIncomingShare(
    mut env: jni::JNIEnv,
    _class: jni::objects::JClass,
    seq: jlong,
    payload_json: JString,
) {
    if payload_json.is_null() {
        return;
    }
    if let Ok(raw) = env.get_string(&payload_json) {
        let s: String = raw.into();
        push_incoming_share_json(seq.max(0) as u64, &s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequence_deduplication_ignores_stale_or_duplicate_entries() {
        let counter = AtomicU64::new(0);
        assert!(record_seq_if_newer(&counter, 1));
        assert!(!record_seq_if_newer(&counter, 1));
        assert!(record_seq_if_newer(&counter, 3));
        assert!(!record_seq_if_newer(&counter, 2));
        assert!(record_seq_if_newer(&counter, 4));
    }

    #[test]
    fn incoming_share_batch_deserializes_camel_case_json() {
        let raw = r#"{
            "seq": 7,
            "batchId": "abc123",
            "subject": "Photo",
            "text": "Hello",
            "files": [
                {
                    "id": "f_0",
                    "path": "/data/cache/incoming_share/abc123/0_pic.jpg",
                    "name": "pic.jpg",
                    "mimeType": "image/jpeg",
                    "sizeBytes": 1024,
                    "error": null
                }
            ]
        }"#;
        let parsed: AndroidIncomingShareBatch = serde_json::from_str(raw).unwrap();
        assert_eq!(parsed.seq, 7);
        assert_eq!(parsed.batch_id, "abc123");
        assert_eq!(parsed.files.len(), 1);
        assert_eq!(parsed.files[0].mime_type, "image/jpeg");
    }

    #[tokio::test]
    async fn wait_on_queue_never_loses_wakeup() {
        use std::future::Future;
        use std::sync::Arc;
        use std::task::{Context, Poll, Wake, Waker};
        use std::time::Duration;

        struct NoopWaker;
        impl Wake for NoopWaker {
            fn wake(self: Arc<Self>) {}
        }

        let queue: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());
        let notify = Notify::new();

        // 1. Pre-queued item resolves immediately.
        queue.lock().unwrap().push_back("nostr:npub1first".to_string());
        let immediate = tokio::time::timeout(
            Duration::from_millis(200),
            wait_on_queue(&queue, &notify),
        )
        .await
        .expect("pre-queued item must resolve immediately");
        assert_eq!(immediate, "nostr:npub1first");

        // 2. Notification arriving while waiter is registered must never be lost.
        let mut fut = std::pin::pin!(wait_on_queue(&queue, &notify));
        let waker = Waker::from(Arc::new(NoopWaker));
        let mut cx = Context::from_waker(&waker);
        assert!(matches!(fut.as_mut().poll(&mut cx), Poll::Pending));

        queue
            .lock()
            .unwrap()
            .push_back("nostr:nevent1second".to_string());
        notify.notify_waiters();

        let delivered = tokio::time::timeout(Duration::from_millis(200), fut)
            .await
            .expect("wakeup must not be lost");
        assert_eq!(delivered, "nostr:nevent1second");

        // 3. `enable()` registers before first poll, catching a `notify_waiters()`
        //    fired in the window between queue inspection and awaiting `notified`.
        let mut enabled_notified = std::pin::pin!(notify.notified());
        enabled_notified.as_mut().enable();
        notify.notify_waiters();
        tokio::time::timeout(Duration::from_millis(200), enabled_notified)
            .await
            .expect("enabled notified future must observe prior notify_waiters()");
    }
}
