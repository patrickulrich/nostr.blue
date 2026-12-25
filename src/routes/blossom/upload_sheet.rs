//! Multi-file Blossom Upload Sheet with:
//! - Cross-platform `FilePicker::pick_multiple` + Dioxus 0.7 `ondrop` (`evt.files()`)
//! - Live **BUD-06 Pre-Upload Check** (`HEAD /upload`) before sending bytes
//! - Upload Mode selector (`BlossomOptimizationMode`: BUD-05 / Client Local / Raw)
//! - Quality slider for client-compressible images
//! - Target server selector using `upload_target_for_selection` (never breaks failover)

use dioxus::html::HasFileData;
use dioxus::prelude::*;

use crate::components::icons::{
    AlertTriangleIcon, CheckCircleIcon, ShieldIcon, TrashIcon, UploadIcon, XIcon,
};
use crate::components::modal::{DialogTitle, ModalSize};
use crate::components::{BlossomServerSelect, Modal};
use crate::hooks::{use_file_picker, FilePicked, FileSpec, PickedFile};
use crate::stores::media::blossom_store::{
    self, BlossomOptimizationMode, PreflightCheckResult, PreflightStatus, BLOSSOM_PREFS,
    UPLOAD_PROGRESS,
};
use crate::utils::media::mime_type_from_filename;

const MAX_UPLOAD_BYTES: usize = 100 * 1024 * 1024;
const ANY_FILE_SPEC: FileSpec = FileSpec {
    accept: "*/*",
    max_bytes: MAX_UPLOAD_BYTES,
};

#[derive(Clone, Debug, PartialEq)]
struct QueuedUploadFile {
    id: u64,
    name: String,
    mime_type: String,
    bytes: Vec<u8>,
    preflight: Option<PreflightCheckResult>,
    status: QueueFileStatus,
}

#[derive(Clone, Debug, PartialEq)]
enum QueueFileStatus {
    Ready,
    Uploading,
    Done { path_label: String },
    Failed(String),
}

#[component]
pub fn UploadSheet(
    #[props(default)]
    initial_files: Vec<PickedFile>,
    on_close: EventHandler<()>,
    on_complete: EventHandler<()>,
) -> Element {
    let modal_shown = use_signal(|| true);
    let picker = use_file_picker();

    let next_id = use_signal(|| 1u64);
    let mut queue = use_signal(move || {
        initial_files
            .into_iter()
            .enumerate()
            .map(|(idx, f)| QueuedUploadFile {
                id: (idx as u64) + 1000,
                name: f.name,
                mime_type: if f.mime_type.is_empty() {
                    "application/octet-stream".to_string()
                } else {
                    f.mime_type
                },
                bytes: f.bytes,
                preflight: None,
                status: QueueFileStatus::Ready,
            })
            .collect::<Vec<_>>()
    });
    let mut mode = use_signal(|| BLOSSOM_PREFS.peek().optimization_mode);
    let mut quality = use_signal(|| 85u8);
    let selected_server = use_signal(blossom_store::get_primary_server);
    let mut uploading = use_signal(|| false);
    let mut preflighting = use_signal(|| false);
    let mut drag_over = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);

    let upload_progress = *UPLOAD_PROGRESS.read();

    let enqueue_picked = move |results: Vec<FilePicked>| {
        let mut next_id = next_id;
        let mut queue = queue;
        let mut error = error;
        let mut errs = Vec::new();
        for res in results {
            match res {
                Ok(file) => {
                    let id = {
                        let cur = *next_id.peek();
                        next_id.set(cur.wrapping_add(1));
                        cur
                    };
                    let mime = if file.mime_type.is_empty() {
                        mime_type_from_filename(&file.name).to_string()
                    } else {
                        file.mime_type
                    };
                    queue.write().push(QueuedUploadFile {
                        id,
                        name: file.name,
                        mime_type: mime,
                        bytes: file.bytes,
                        preflight: None,
                        status: QueueFileStatus::Ready,
                    });
                }
                Err(e) => errs.push(e),
            }
        }
        if !errs.is_empty() {
            error.set(Some(errs.join("; ")));
        }
    };

    // Run BUD-06 HEAD /upload preflight across all queued files against the active server.
    let handle_preflight = move |_| {
        if *preflighting.peek() {
            return;
        }
        let target_server = selected_server.read().clone();
        let files: Vec<(u64, String, Vec<u8>)> = queue
            .peek()
            .iter()
            .filter(|f| matches!(f.status, QueueFileStatus::Ready))
            .map(|f| (f.id, f.mime_type.clone(), f.bytes.clone()))
            .collect();
        if files.is_empty() {
            return;
        }
        preflighting.set(true);
        error.set(None);
        spawn(async move {
            for (id, mime, bytes) in files {
                let res = blossom_store::preflight_upload_check(&bytes, &mime, Some(&target_server)).await;
                let mut q = queue.write();
                if let Some(slot) = q.iter_mut().find(|f| f.id == id) {
                    slot.preflight = Some(res);
                }
            }
            preflighting.set(false);
        });
    };

    let handle_upload_all = move |_| {
        if *uploading.peek() {
            return;
        }
        let pending_ids: Vec<u64> = queue
            .peek()
            .iter()
            .filter(|f| matches!(f.status, QueueFileStatus::Ready | QueueFileStatus::Failed(_)))
            .map(|f| f.id)
            .collect();
        if pending_ids.is_empty() {
            return;
        }
        let chosen_mode = *mode.read();
        let q_val = *quality.read();
        let server_override = blossom_store::upload_target_for_selection(&selected_server.read());

        uploading.set(true);
        error.set(None);

        spawn(async move {
            let mut any_ok = false;
            for id in pending_ids {
                let maybe_file = {
                    let mut q = queue.write();
                    let found = q.iter_mut().find(|f| f.id == id);
                    if let Some(slot) = found {
                        slot.status = QueueFileStatus::Uploading;
                        Some((slot.bytes.clone(), slot.mime_type.clone()))
                    } else {
                        None
                    }
                };
                let Some((bytes, mime)) = maybe_file else {
                    continue;
                };
                let res = blossom_store::upload_file_with_options(
                    bytes,
                    mime,
                    q_val,
                    server_override.clone(),
                    chosen_mode,
                )
                .await;
                let mut q = queue.write();
                if let Some(slot) = q.iter_mut().find(|f| f.id == id) {
                    match res {
                        Ok(meta) => {
                            any_ok = true;
                            let path_label = match meta.path {
                                blossom_store::UploadPath::Dedupe => "BUD-13 / Dedupe",
                                blossom_store::UploadPath::Media => "BUD-05 /media",
                                blossom_store::UploadPath::Upload => "BUD-02 /upload",
                            };
                            slot.status = QueueFileStatus::Done {
                                path_label: path_label.to_string(),
                            };
                        }
                        Err(e) => {
                            slot.status = QueueFileStatus::Failed(e);
                        }
                    }
                }
            }
            uploading.set(false);
            if any_ok {
                on_complete.call(());
            }
        });
    };

    let files_snapshot = queue.read().clone();
    let ready_count = files_snapshot
        .iter()
        .filter(|f| matches!(f.status, QueueFileStatus::Ready | QueueFileStatus::Failed(_)))
        .count();
    let has_compressible_image = files_snapshot
        .iter()
        .any(|f| blossom_store::is_image_compressible(&f.mime_type));

    rsx! {
        Modal {
            open: modal_shown,
            size: ModalSize::Lg,
            class: "rounded-2xl overflow-hidden flex flex-col max-h-[90vh]".to_string(),
            on_close: Some(EventHandler::new(move |_| {
                if !*uploading.peek() {
                    on_close.call(());
                }
            })),

            // Header
            div { class: "flex items-center justify-between px-5 py-4 border-b border-border",
                div {
                    DialogTitle { class: "text-base font-semibold text-foreground", "Upload to Blossom" }
                    p { class: "text-xs text-muted-foreground",
                        "Multi-file upload · BUD-06 preflight · BUD-13 / BUD-05 / BUD-02"
                    }
                }
                button {
                    r#type: "button",
                    disabled: *uploading.read(),
                    aria_label: "Close upload dialog",
                    class: "p-1.5 rounded-lg text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer disabled:opacity-40",
                    onclick: move |_| on_close.call(()),
                    XIcon { class: "w-4 h-4".to_string() }
                }
            }

            // Body
            div { class: "flex-1 overflow-y-auto scrollbar-styled p-5 space-y-4",
                // Dropzone + cross-platform multi-file picker
                div {
                    class: if *drag_over.read() {
                        "rounded-2xl border-2 border-dashed border-primary bg-primary/[0.08] p-6 text-center transition"
                    } else {
                        "rounded-2xl border-2 border-dashed border-border bg-muted/25 hover:border-primary/50 p-6 text-center transition"
                    },
                    ondragover: move |evt| {
                        evt.prevent_default();
                        drag_over.set(true);
                    },
                    ondragleave: move |_| drag_over.set(false),
                    ondrop: move |evt: Event<DragData>| async move {
                        evt.prevent_default();
                        drag_over.set(false);
                        let dropped = evt.files();
                        let mut picked = Vec::with_capacity(dropped.len());
                        for file in dropped {
                            let name = file.name();
                            match file.read_bytes().await {
                                Ok(bytes) => {
                                    if bytes.len() > MAX_UPLOAD_BYTES {
                                        picked.push(Err(format!("{name} exceeds 100 MB limit")));
                                    } else {
                                        let mime = file
                                            .content_type()
                                            .filter(|m| !m.is_empty())
                                            .unwrap_or_else(|| mime_type_from_filename(&name).to_string());
                                        picked.push(Ok(PickedFile {
                                            name,
                                            bytes: bytes.to_vec(),
                                            mime_type: mime,
                                        }));
                                    }
                                }
                                Err(e) => picked.push(Err(format!("Failed to read {name}: {e}"))),
                            }
                        }
                        if !picked.is_empty() {
                            enqueue_picked(picked);
                        }
                    },
                    div { class: "flex flex-col items-center gap-2",
                        div { class: "w-11 h-11 rounded-full bg-primary/10 text-primary flex items-center justify-center",
                            UploadIcon { class: "w-5 h-5".to_string() }
                        }
                        p { class: "text-sm font-medium text-foreground",
                            "Drop files here or select multiple files"
                        }
                        p { class: "text-xs text-muted-foreground",
                            "Images, videos, HLS playlists/segments, audio, or any binary up to 100 MB"
                        }
                        div { class: "pt-1",
                            button {
                                r#type: "button",
                                disabled: *uploading.read(),
                                class: "px-4 py-2 rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-semibold transition cursor-pointer disabled:opacity-50",
                                onclick: move |_| {
                                    picker.pick_multiple(ANY_FILE_SPEC, move |results| {
                                        enqueue_picked(results);
                                    });
                                },
                                "Choose Files"
                            }
                            input {
                                id: "{picker.input_id()}",
                                class: "hidden",
                                r#type: "file",
                                multiple: true,
                                accept: "*/*",
                                onchange: move |_| {
                                    picker.take_input_multiple(ANY_FILE_SPEC, move |results| {
                                        enqueue_picked(results);
                                        picker.clear();
                                    });
                                },
                            }
                        }
                    }
                }

                // Queued files list + BUD-06 preflight badges
                if !files_snapshot.is_empty() {
                    div { class: "space-y-2",
                        div { class: "flex items-center justify-between gap-2",
                            span { class: "text-xs font-semibold text-foreground",
                                "Queue ({files_snapshot.len()} file(s))"
                            }
                            button {
                                r#type: "button",
                                disabled: *preflighting.read() || *uploading.read() || ready_count == 0,
                                class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-lg border border-border bg-background hover:bg-accent text-xs font-medium text-foreground transition cursor-pointer disabled:opacity-50",
                                onclick: handle_preflight,
                                ShieldIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                                if *preflighting.read() { "Checking BUD-06…" } else { "Run BUD-06 Preflight" }
                            }
                        }
                        div { class: "space-y-1.5 max-h-48 overflow-y-auto scrollbar-styled",
                            for f in files_snapshot.iter() {
                                {
                                    let fid = f.id;
                                    let size_str = blossom_store::format_bytes(f.bytes.len() as u64);
                                    rsx! {
                                        div {
                                            key: "{fid}",
                                            class: "flex items-center justify-between gap-2 p-2.5 rounded-xl border border-border bg-background/70 text-xs",
                                            div { class: "min-w-0 flex-1 space-y-0.5",
                                                div { class: "flex items-center gap-1.5",
                                                    span { class: "font-medium text-foreground truncate", "{f.name}" }
                                                    span { class: "text-[11px] text-muted-foreground shrink-0", "{size_str}" }
                                                }
                                                div { class: "flex flex-wrap items-center gap-1.5 text-[11px]",
                                                    span { class: "font-mono text-muted-foreground", "{f.mime_type}" }
                                                    if let Some(ref pf) = f.preflight {
                                                        match &pf.status {
                                                            PreflightStatus::Ready => rsx! {
                                                                span { class: "px-1.5 py-0.2 rounded bg-emerald-500/15 text-emerald-700 dark:text-emerald-300 font-medium",
                                                                    "BUD-06 OK"
                                                                }
                                                            },
                                                            PreflightStatus::PaymentRequired { requests } => rsx! {
                                                                span { class: "px-1.5 py-0.2 rounded bg-amber-500/15 text-amber-700 dark:text-amber-300 font-medium",
                                                                    "402 Paid ({requests.len()} option(s))"
                                                                }
                                                            },
                                                            PreflightStatus::Rejected { reason } => rsx! {
                                                                span { class: "px-1.5 py-0.2 rounded bg-destructive/15 text-destructive font-medium",
                                                                    "Rejected: {reason}"
                                                                }
                                                            },
                                                            PreflightStatus::Unsupported => rsx! {
                                                                span { class: "px-1.5 py-0.2 rounded bg-muted text-muted-foreground",
                                                                    "Preflight unsupported"
                                                                }
                                                            },
                                                        }
                                                    }
                                                    match &f.status {
                                                        QueueFileStatus::Uploading => rsx! {
                                                            span { class: "text-primary font-medium", "Uploading…" }
                                                        },
                                                        QueueFileStatus::Done { path_label } => rsx! {
                                                            span { class: "inline-flex items-center gap-0.5 text-emerald-600 dark:text-emerald-400 font-medium",
                                                                CheckCircleIcon { class: "w-3 h-3".to_string() }
                                                                "{path_label}"
                                                            }
                                                        },
                                                        QueueFileStatus::Failed(err) => rsx! {
                                                            span { class: "text-destructive font-medium truncate max-w-[220px]",
                                                                "{err}"
                                                            }
                                                        },
                                                        QueueFileStatus::Ready => rsx! {},
                                                    }
                                                }
                                            }
                                            if !*uploading.read() {
                                                button {
                                                    r#type: "button",
                                                    aria_label: "Remove from queue",
                                                    class: "p-1 rounded-lg text-muted-foreground hover:text-destructive hover:bg-destructive/10 cursor-pointer shrink-0",
                                                    onclick: move |_| {
                                                        queue.write().retain(|item| item.id != fid);
                                                    },
                                                    TrashIcon { class: "w-3.5 h-3.5".to_string() }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Upload Mode selector (BUD-05 / Client / Raw)
                div { class: "space-y-1.5",
                    label { class: "block text-xs font-semibold text-foreground", "Processing Mode" }
                    div { class: "grid grid-cols-1 sm:grid-cols-3 gap-2",
                        for opt in [
                            BlossomOptimizationMode::ServerBud05,
                            BlossomOptimizationMode::ClientLocal,
                            BlossomOptimizationMode::RawOriginal,
                        ] {
                            {
                                let active = *mode.read() == opt;
                                rsx! {
                                    button {
                                        key: "{opt:?}",
                                        r#type: "button",
                                        disabled: *uploading.read(),
                                        class: if active {
                                            "p-2.5 rounded-xl border-2 border-primary bg-primary/[0.06] text-left cursor-pointer"
                                        } else {
                                            "p-2.5 rounded-xl border border-border bg-background hover:border-primary/40 text-left cursor-pointer"
                                        },
                                        onclick: move |_| mode.set(opt),
                                        div { class: "text-xs font-semibold text-foreground", "{opt.label()}" }
                                        p { class: "text-[11px] text-muted-foreground mt-0.5 line-clamp-2", "{opt.description()}" }
                                    }
                                }
                            }
                        }
                    }
                }

                // Quality slider when client-compressible images are queued and not Raw mode
                if has_compressible_image && *mode.read() != BlossomOptimizationMode::RawOriginal {
                    div { class: "space-y-1.5",
                        div { class: "flex items-center justify-between text-xs",
                            span { class: "font-medium text-foreground", "Image Quality" }
                            span { class: "font-mono text-muted-foreground", "{quality}%" }
                        }
                        input {
                            r#type: "range",
                            min: "30",
                            max: "100",
                            step: "5",
                            disabled: *uploading.read(),
                            value: "{quality}",
                            class: "w-full accent-primary cursor-pointer",
                            oninput: move |e| {
                                if let Ok(v) = e.value().parse::<u8>() {
                                    quality.set(v);
                                }
                            },
                        }
                    }
                }

                // Target server override
                BlossomServerSelect {
                    selected: selected_server,
                    label: Some("Primary Target Server (keeping your primary preserves multi-server failover)".to_string()),
                    disabled: *uploading.read(),
                }

                if let Some(err) = error.read().as_ref() {
                    div { class: "p-3 rounded-xl bg-destructive/10 border border-destructive/25 text-destructive text-xs flex items-center gap-2",
                        AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                        span { "{err}" }
                    }
                }
            }

            // Footer
            div { class: "px-5 py-3.5 border-t border-border flex items-center justify-between gap-3",
                div { class: "text-xs text-muted-foreground",
                    if *uploading.read() {
                        if let Some(pct) = upload_progress {
                            "Uploading… {pct:.0}%"
                        } else {
                            "Uploading…"
                        }
                    } else {
                        "{ready_count} file(s) ready"
                    }
                }
                div { class: "flex items-center gap-2",
                    button {
                        r#type: "button",
                        disabled: *uploading.read(),
                        class: "px-3.5 py-2 rounded-xl border border-border text-xs font-medium text-foreground hover:bg-accent transition cursor-pointer disabled:opacity-40",
                        onclick: move |_| on_close.call(()),
                        "Close"
                    }
                    button {
                        r#type: "button",
                        disabled: *uploading.read() || ready_count == 0,
                        class: "inline-flex items-center gap-1.5 px-4 py-2 rounded-xl bg-primary text-primary-foreground hover:bg-primary/90 text-xs font-semibold transition cursor-pointer disabled:opacity-50",
                        onclick: handle_upload_all,
                        UploadIcon { class: "w-3.5 h-3.5".to_string() }
                        if *uploading.read() {
                            "Uploading…"
                        } else {
                            "Upload {ready_count} File(s)"
                        }
                    }
                }
            }
        }
    }
}
