//! Git Web Worker bridge for Rust/WASM
//!
//! Provides async interface to the isomorphic-git Web Worker.
//! Follows the same pattern as voice_recorder.rs for JS interop.
use crate::services::git_types::{CommitDetailEntry, CommitEntry, FileEntry};
use js_sys::Reflect;
use wasm_bindgen::prelude::*;
/// Git Worker manager - follows voice_recorder.rs pattern
/// Worker is initialized globally via window.gitWorkerManager
pub struct GitWorkerManager;
impl GitWorkerManager {
    /// Initialize the git worker (call once on app startup)
    /// Waits for the worker to send 'ready' message before returning.
    pub async fn init() -> Result<(), String> {
        let script = r#"
            (async function() {
                if (window.gitWorkerManager && window.gitWorkerManager.ready) {
                    return { success: true };
                }
                if (window.__gitWorkerInitPromise) {
                    return window.__gitWorkerInitPromise;
                }

                window.__gitWorkerInitPromise = new Promise((resolveInit, rejectInit) => {
                    let settled = false;
                    const settleResolve = (val) => {
                        if (!settled) {
                            settled = true;
                            resolveInit(val);
                        }
                    };
                    const settleReject = (err) => {
                        if (!settled) {
                            settled = true;
                            window.__gitWorkerInitPromise = null;
                            rejectInit(err);
                        }
                    };

                    const timeoutId = setTimeout(() => {
                        if (window.gitWorkerManager && window.gitWorkerManager.worker) {
                            try { window.gitWorkerManager.worker.terminate(); } catch (_) {}
                            window.gitWorkerManager.ready = false;
                        }
                        settleReject(new Error('Git worker initialization timed out after 30s'));
                    }, 30000);

                    if (window.gitWorkerManager && window.gitWorkerManager.worker) {
                        try { window.gitWorkerManager.worker.terminate(); } catch (_) {}
                    }

                    const mgr = {
                        worker: new Worker('/git-worker.js', { type: 'module' }),
                        nextId: 0,
                        pending: new Map(),
                        cloneInFlight: new Map(),
                        ready: false,

                        call(method, params) {
                            if (!this.ready) {
                                return Promise.reject(new Error('Git worker is not ready'));
                            }
                            if (method === 'clone' && params && params.dir) {
                                const existing = this.cloneInFlight.get(params.dir);
                                if (existing) return existing;
                            }
                            const id = ++this.nextId;
                            const timeoutMs = (method === 'clone' || method === 'fetchRef') ? 90000 : 30000;
                            const p = new Promise((resolve, reject) => {
                                const timerId = setTimeout(() => {
                                    if (this.pending.delete(id)) {
                                        reject(new Error(`Git worker RPC '${method}' timed out after ${timeoutMs / 1000}s`));
                                    }
                                }, timeoutMs);
                                this.pending.set(id, {
                                    resolve: (val) => { clearTimeout(timerId); resolve(val); },
                                    reject: (err) => { clearTimeout(timerId); reject(err); },
                                });
                                try {
                                    this.worker.postMessage({ id, method, params });
                                } catch (postErr) {
                                    clearTimeout(timerId);
                                    this.pending.delete(id);
                                    reject(postErr);
                                }
                            });
                            if (method === 'clone' && params && params.dir) {
                                this.cloneInFlight.set(params.dir, p);
                                p.finally(() => {
                                    if (this.cloneInFlight.get(params.dir) === p) {
                                        this.cloneInFlight.delete(params.dir);
                                    }
                                });
                            }
                            return p;
                        }
                    };
                    window.gitWorkerManager = mgr;

                    mgr.worker.onmessage = (e) => {
                        const { id, type, result, error } = e.data;
                        if (type === 'ready') {
                            console.log('[GitWorker] Worker ready');
                            mgr.ready = true;
                            clearTimeout(timeoutId);
                            settleResolve({ success: true });
                            return;
                        }
                        if (type === 'progress') {
                            console.log('[GitWorker] Progress:', e.data);
                            return;
                        }
                        const handler = mgr.pending.get(id);
                        if (handler) {
                            mgr.pending.delete(id);
                            if (type === 'error') {
                                handler.reject(new Error(error));
                            } else {
                                handler.resolve(result);
                            }
                        }
                    };

                    mgr.worker.onerror = (e) => {
                        console.error('[GitWorker] Worker error:', e);
                        clearTimeout(timeoutId);
                        mgr.ready = false;
                        try { mgr.worker.terminate(); } catch (_) {}
                        const err = new Error('Git worker error: ' + (e.message || 'crashed'));
                        for (const handler of mgr.pending.values()) {
                            handler.reject(err);
                        }
                        mgr.pending.clear();
                        mgr.cloneInFlight.clear();
                        if (window.gitWorkerManager === mgr) {
                            window.gitWorkerManager = null;
                        }
                        window.__gitWorkerInitPromise = null;
                        settleReject(err);
                    };
                });

                return window.__gitWorkerInitPromise;
            })()
        "#;
        let promise =
            js_sys::eval(script).map_err(|e| format!("Failed to init git worker: {:?}", e))?;
        let promise = js_sys::Promise::from(promise);
        wasm_bindgen_futures::JsFuture::from(promise)
            .await
            .map_err(|e| format!("Git worker init failed: {:?}", e))?;
        Self::update_grasp_servers();
        log::info!("Git worker initialized");
        Ok(())
    }
    /// Check if git worker is initialized and ready
    pub fn is_initialized() -> bool {
        let Some(window) = web_sys::window() else {
            return false;
        };
        let Ok(mgr) = Reflect::get(&window, &JsValue::from_str("gitWorkerManager")) else {
            return false;
        };
        if mgr.is_undefined() || mgr.is_null() {
            return false;
        }
        Reflect::get(&mgr, &JsValue::from_str("ready"))
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    }
    /// Clone a repository (shallow by default)
    pub async fn clone_repo(url: &str, dir: &str, depth: u32) -> Result<(), String> {
        Self::call_method(
            "clone",
            &serde_json::json!({ "url": url, "dir": dir, "depth": depth }),
        )
        .await?;
        Ok(())
    }
    /// List files in a directory at a given ref
    pub async fn list_files(
        dir: &str,
        path: &str,
        git_ref: &str,
    ) -> Result<Vec<FileEntry>, String> {
        let result = Self::call_method(
            "listFiles",
            &serde_json::json!({ "dir": dir, "path": path, "ref": git_ref }),
        )
        .await?;
        serde_wasm_bindgen::from_value(result).map_err(|e| format!("Parse error: {:?}", e))
    }
    /// Read file content as raw bytes at a given ref (binary-safe)
    pub async fn read_file_bytes(
        dir: &str,
        filepath: &str,
        git_ref: &str,
    ) -> Result<Vec<u8>, String> {
        let result = Self::call_method(
            "readFileBytes",
            &serde_json::json!({ "dir": dir, "filepath": filepath, "ref": git_ref }),
        )
        .await?;
        if let Ok(arr) = result.clone().dyn_into::<js_sys::Uint8Array>() {
            return Ok(arr.to_vec());
        }
        let nums: Vec<u8> = serde_wasm_bindgen::from_value(result)
            .map_err(|e| format!("Parse error: {:?}", e))?;
        Ok(nums)
    }

    /// Read file content at a given ref
    pub async fn read_file(dir: &str, filepath: &str, git_ref: &str) -> Result<String, String> {
        let result = Self::call_method(
            "readFile",
            &serde_json::json!({ "dir": dir, "filepath": filepath, "ref": git_ref }),
        )
        .await?;
        result
            .as_string()
            .ok_or_else(|| "Expected string result".to_string())
    }
    /// List branches
    pub async fn get_branches(dir: &str) -> Result<Vec<String>, String> {
        let result = Self::call_method("branches", &serde_json::json!({ "dir": dir })).await?;
        serde_wasm_bindgen::from_value(result).map_err(|e| format!("Parse error: {:?}", e))
    }
    /// List tags
    pub async fn get_tags(dir: &str) -> Result<Vec<String>, String> {
        let result = Self::call_method("tags", &serde_json::json!({ "dir": dir })).await?;
        serde_wasm_bindgen::from_value(result).map_err(|e| format!("Parse error: {:?}", e))
    }
    /// Fetch an additional ref or deeper commit history on demand
    pub async fn fetch_ref(url: &str, dir: &str, git_ref: Option<&str>, depth: u32) -> Result<(), String> {
        Self::call_method(
            "fetchRef",
            &serde_json::json!({ "url": url, "dir": dir, "ref": git_ref, "depth": depth }),
        )
        .await?;
        Ok(())
    }
    /// Get commit details and unified patch diff for a single commit SHA
    pub async fn commit_detail(dir: &str, sha: &str) -> Result<CommitDetailEntry, String> {
        let result = Self::call_method(
            "commitDetail",
            &serde_json::json!({ "dir": dir, "sha": sha }),
        )
        .await?;
        serde_wasm_bindgen::from_value(result).map_err(|e| format!("Parse error: {:?}", e))
    }
    /// Check if repo exists in cache
    pub async fn repo_exists(dir: &str) -> bool {
        if let Ok(result) = Self::call_method("status", &serde_json::json!({ "dir": dir })).await {
            Reflect::get(&result, &JsValue::from_str("exists"))
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
        } else {
            false
        }
    }
    /// Get commit log
    pub async fn get_log(dir: &str, git_ref: &str, depth: u32) -> Result<Vec<CommitEntry>, String> {
        let result = Self::call_method(
            "log",
            &serde_json::json!({ "dir": dir, "ref": git_ref, "depth": depth }),
        )
        .await?;
        serde_wasm_bindgen::from_value(result).map_err(|e| format!("Parse error: {:?}", e))
    }
    /// List all file paths recursively (flat list for fuzzy finder)
    pub async fn list_all_paths(dir: &str, git_ref: &str) -> Result<Vec<String>, String> {
        let result = Self::call_method(
            "listAllPaths",
            &serde_json::json!({ "dir": dir, "ref": git_ref }),
        )
        .await?;
        serde_wasm_bindgen::from_value(result).map_err(|e| format!("Parse error: {:?}", e))
    }
    /// Compare two refs and generate unified diff
    pub async fn diff_refs(dir: &str, base: &str, head: &str) -> Result<String, String> {
        let result = Self::call_method(
            "diff",
            &serde_json::json!({ "dir": dir, "base": base, "head": head }),
        )
        .await?;
        result
            .as_string()
            .ok_or_else(|| "Expected string result".to_string())
    }
    /// Internal: invoke `window.gitWorkerManager.call(method, params)` directly
    /// via JS reflection (structured `serde_wasm_bindgen` objects, zero `eval`
    /// string interpolation).
    async fn call_method(method: &str, params: &serde_json::Value) -> Result<JsValue, String> {
        if !Self::is_initialized() {
            Self::init().await?;
        }
        let window = web_sys::window().ok_or_else(|| "No window object".to_string())?;
        let mgr = Reflect::get(&window, &JsValue::from_str("gitWorkerManager"))
            .map_err(|e| format!("Missing gitWorkerManager: {:?}", e))?;
        if mgr.is_undefined() || mgr.is_null() {
            return Err("Git worker is not initialized".to_string());
        }
        let call_fn = Reflect::get(&mgr, &JsValue::from_str("call"))
            .map_err(|e| format!("Missing gitWorkerManager.call: {:?}", e))?
            .dyn_into::<js_sys::Function>()
            .map_err(|_| "gitWorkerManager.call is not a function".to_string())?;
        use serde::Serialize as _;
        let params_js = params
            .serialize(&serde_wasm_bindgen::Serializer::json_compatible())
            .map_err(|e| format!("Failed to serialize worker params: {:?}", e))?;
        let promise = call_fn
            .call2(&mgr, &JsValue::from_str(method), &params_js)
            .map_err(|e| format!("Worker call failed: {:?}", e))?;
        let promise = js_sys::Promise::from(promise);
        wasm_bindgen_futures::JsFuture::from(promise)
            .await
            .map_err(|e| {
                if let Some(err) = e.as_string() {
                    err
                } else if let Some(obj) = e.dyn_ref::<js_sys::Object>() {
                    if let Ok(msg) = Reflect::get(obj, &JsValue::from_str("message")) {
                        msg.as_string().unwrap_or_else(|| format!("{:?}", e))
                    } else {
                        format!("{:?}", e)
                    }
                } else {
                    format!("Worker call failed: {:?}", e)
                }
            })
    }
    /// Send updated GRASP server list to the web worker
    /// This is a fire-and-forget message (no RPC response expected)
    pub fn update_grasp_servers() {
        use crate::stores::grasp_servers;
        if !Self::is_initialized() {
            log::warn!("Cannot update GRASP servers: worker not initialized");
            return;
        }
        let servers = grasp_servers::get_grasp_servers();
        let Some(window) = web_sys::window() else {
            return;
        };
        let Ok(mgr) = Reflect::get(&window, &JsValue::from_str("gitWorkerManager")) else {
            return;
        };
        let Ok(worker) = Reflect::get(&mgr, &JsValue::from_str("worker")) else {
            return;
        };
        let Ok(post_msg) = Reflect::get(&worker, &JsValue::from_str("postMessage"))
            .and_then(|f| f.dyn_into::<js_sys::Function>())
        else {
            return;
        };
        let payload = serde_json::json!({
            "type": "updateGraspServers",
            "servers": servers,
        });
        use serde::Serialize as _;
        let Ok(payload_js) = payload.serialize(&serde_wasm_bindgen::Serializer::json_compatible())
        else {
            return;
        };
        if let Err(e) = post_msg.call1(&worker, &payload_js) {
            log::warn!("Failed to send GRASP servers to worker: {:?}", e);
        } else {
            log::debug!("Sent {} GRASP servers to git worker", servers.len());
        }
    }
}
