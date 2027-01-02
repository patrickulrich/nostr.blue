//! Single bidirectional `document::Eval` bridge to `public/verts-stage.js`.
//!
//! - On `web`: lazy-loads `/verts-stage.js` on demand via
//!   `platform::dom::ensure_script_loaded` (network-first in `public/sw.js`).
//! - On `native` (`desktop`, `mobile`, `playstore`): injects the bundled copy of
//!   `public/verts-stage.js` idempotently into the WebView (mirroring
//!   `crates/core/src/utils/audio/hls.rs`), avoiding missing-asset bugs while
//!   keeping `main.wasm` untouched.

use dioxus::document;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_STAGE_INSTANCE_ID: AtomicU64 = AtomicU64::new(1);

#[cfg(not(feature = "web"))]
const VERTS_STAGE_JS: &str = include_str!("../../../../../../../public/verts-stage.js");

/// Allocate a unique instance identifier for a mounted `VertsPlayer` stage.
pub(crate) fn next_stage_instance_id() -> String {
    format!(
        "verts-stage-{}",
        NEXT_STAGE_INSTANCE_ID.fetch_add(1, Ordering::Relaxed)
    )
}

/// Ensure `window.vertsStage` is loaded and ready in the current browser / WebView.
pub(crate) async fn ensure_verts_stage_script() -> Result<(), String> {
    #[cfg(feature = "web")]
    {
        crate::platform::dom::ensure_script_loaded("/verts-stage.js").await?;
        Ok(())
    }
    #[cfg(not(feature = "web"))]
    {
        let script = format!(
            "if (!window.vertsStage || window.vertsStage.__version !== 1) {{ {} }} return Boolean(window.vertsStage);",
            VERTS_STAGE_JS
        );
        match document::eval(&script).await {
            Ok(val) if val.as_bool() == Some(true) => Ok(()),
            Ok(_) => Err("verts-stage.js failed to register window.vertsStage".to_string()),
            Err(e) => Err(format!("Failed to inject verts-stage.js: {e:?}")),
        }
    }
}

/// Compact WebVTT cue passed from Rust into `verts-stage.js` for boundary-only
/// subtitle emission (never touches `<track>` / `crossorigin="anonymous"`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct StageCaptionCue {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

/// One sequential lookahead prefetch job queued into `verts-stage.js` (Web).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WebPrefetchJob {
    pub url: String,
    pub max_bytes: usize,
    pub materialize_slot: bool,
}

/// Typed commands sent from Rust to `public/verts-stage.js` over the single
/// streaming `document::Eval` channel.
#[derive(Clone, Debug, Serialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
#[allow(dead_code)]
pub(crate) enum StageCmd {
    #[serde(rename_all = "camelCase")]
    SetStageMeta {
        active_dom_id: String,
        next_dom_id: String,
        prev_dom_id: String,
        at_top: bool,
        at_bottom: bool,
        modal_open: bool,
    },
    #[serde(rename_all = "camelCase")]
    ConfigureSlot {
        dom_id: String,
        is_active: bool,
        is_hls: bool,
        preserve_hls: bool,
        muted: bool,
        playback_rate: f64,
        resume_secs: Option<f64>,
        should_play: bool,
    },
    #[serde(rename_all = "camelCase")]
    TogglePlayPause {
        dom_id: String,
    },
    #[serde(rename_all = "camelCase")]
    SetMuted {
        dom_id: String,
        muted: bool,
    },
    #[serde(rename_all = "camelCase")]
    SetPlaybackRate {
        dom_id: String,
        rate: f64,
    },
    #[serde(rename_all = "camelCase")]
    Seek {
        dom_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        fraction: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        delta_secs: Option<f64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        secs: Option<f64>,
    },
    #[serde(rename_all = "camelCase")]
    SetScrubbing {
        scrubbing: bool,
    },
    #[serde(rename_all = "camelCase")]
    SetCues {
        dom_id: String,
        cues: Vec<StageCaptionCue>,
    },
    #[serde(rename_all = "camelCase")]
    PrefetchSync {
        paused: bool,
        abort_in_flight: bool,
        max_clip_bytes: usize,
        jobs: Vec<WebPrefetchJob>,
    },
    #[serde(rename_all = "camelCase")]
    EnsureSlotUrl {
        url: String,
    },
    #[serde(rename_all = "camelCase")]
    ReleaseSlotUrl {
        url: String,
    },
    #[serde(rename_all = "camelCase")]
    TrimCache {
        critical: bool,
        keep_url: Option<String>,
    },
    ClearCache,
    #[serde(rename_all = "camelCase")]
    ProbeUrl {
        req_id: u64,
        url: String,
    },
    #[serde(rename_all = "camelCase")]
    FetchAuthBlob {
        req_id: u64,
        dom_id: String,
        url: String,
        auth_header: String,
    },
    #[serde(rename_all = "camelCase")]
    SetMediaSession {
        title: String,
        artist: String,
        artwork: Option<String>,
        playing: bool,
    },
    ClearMediaSession,
    Dispose,
}

/// Typed events streamed from `public/verts-stage.js` back into Rust over the
/// single `document::Eval` channel.
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(dead_code)]
pub(crate) enum StageEvent {
    #[serde(rename_all = "camelCase")]
    Metadata {
        dom_id: String,
        width: u32,
        height: u32,
        duration: f64,
    },
    #[serde(rename_all = "camelCase")]
    PlayOutcome {
        dom_id: String,
        outcome: String,
    },
    #[serde(rename_all = "camelCase")]
    SwipeStep {
        delta: i32,
    },
    PullRefresh,
    PinchToggleImmersive,
    #[serde(rename_all = "camelCase")]
    PeekChange {
        active: bool,
    },
    #[serde(rename_all = "camelCase")]
    StaleFailover {
        dom_id: String,
    },
    #[serde(rename_all = "camelCase")]
    LoopCompleted {
        dom_id: String,
    },
    #[serde(rename_all = "camelCase")]
    CaptionCue {
        dom_id: String,
        text: String,
    },
    #[serde(rename_all = "camelCase")]
    EditableFocus {
        active: bool,
    },
    #[serde(rename_all = "camelCase")]
    VisibilityChange {
        hidden: bool,
    },
    #[serde(rename_all = "camelCase")]
    NetworkInfo {
        save_data: bool,
        effective_type: String,
    },
    #[serde(rename_all = "camelCase")]
    ViewportChange {
        is_desktop: bool,
    },
    #[serde(rename_all = "camelCase")]
    SlotObjectUrl {
        url: String,
        object_url: String,
    },
    #[serde(rename_all = "camelCase")]
    SlotBlobRevoked {
        url: String,
        blob_url: String,
    },
    #[serde(rename_all = "camelCase")]
    PrefetchMetric {
        bytes: u64,
        elapsed_ms: u64,
    },
    #[serde(rename_all = "camelCase")]
    ProbeResult {
        req_id: u64,
        status: u16,
        retry_after_secs: Option<u64>,
        cors_opaque: bool,
    },
    #[serde(rename_all = "camelCase")]
    AuthBlobResult {
        req_id: u64,
        dom_id: String,
        object_url: Option<String>,
        error: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    MediaSessionAction {
        action: String,
    },
}

/// Open the single long-lived bidirectional `document::Eval` channel for one
/// mounted `VertsPlayer` stage. Caller receives events via `eval.recv::<StageEvent>().await`
/// and sends commands via `eval.send(&StageCmd::...)`.
pub(crate) fn open_stage_bridge(instance_id: &str, container_id: &str) -> document::Eval {
    let instance_json = serde_json::to_string(instance_id).unwrap_or_else(|_| "\"\"".to_string());
    let container_json =
        serde_json::to_string(container_id).unwrap_or_else(|_| "\"\"".to_string());
    let script = format!(
        r#"
        const instanceId = {instance_id};
        const containerId = {container_id};
        if (!window.vertsStage) {{
            return false;
        }}
        window.vertsStage.mount(instanceId, containerId, (evt) => {{
            try {{ dioxus.send(evt); }} catch (_) {{}}
        }});
        while (true) {{
            let cmd;
            try {{
                cmd = await dioxus.recv();
            }} catch (_) {{
                break;
            }}
            if (!cmd || cmd.cmd === 'dispose') {{
                window.vertsStage.dispose(instanceId);
                break;
            }}
            window.vertsStage.send(instanceId, cmd);
        }}
        window.vertsStage.dispose(instanceId);
        return true;
        "#,
        instance_id = instance_json,
        container_id = container_json,
    );
    document::eval(&script)
}

/// Synchronously kick off disposal for a `VertsPlayer` stage inside `use_drop`.
pub(crate) fn dispose_stage_bridge(instance_id: &str) {
    if dioxus::core::try_consume_context::<std::rc::Rc<dyn dioxus::document::Document>>().is_none() {
        return;
    }
    let eval = document::eval(
        r#"
        const id = await dioxus.recv();
        if (window.vertsStage && typeof window.vertsStage.dispose === 'function') {
            window.vertsStage.dispose(id);
        }
        "#,
    );
    let _ = eval.send(instance_id);
}
