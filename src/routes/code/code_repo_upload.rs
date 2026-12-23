//! Repository File Upload
//!
//! Upload files to Blossom servers for use with a repository.
//! Uses cross-platform `use_file_picker` (Web, Desktop, Mobile) + drag-and-drop
//! and drains uploaded files incrementally so partial failures never duplicate uploads.
use crate::components::code::CodeRepoShell;
use crate::components::{icons, ApiAuthRequiredState};
use crate::hooks::use_file_picker::{use_file_picker, FileSpec, PickedFile};
use crate::hooks::use_code_repo;
use crate::platform::clipboard::copy_to_clipboard;
use crate::routes::Route;
use crate::stores::{auth_store, blossom_store};
use crate::utils::format::display_server_url;
use dioxus::html::HasFileData;
use dioxus::prelude::*;

/// Maximum file size: 50 MB
const MAX_FILE_SIZE: usize = 50_000_000;

const UPLOAD_FILE_SPEC: FileSpec = FileSpec {
    accept: "*/*",
    max_bytes: MAX_FILE_SIZE,
};

#[derive(Clone, Debug)]
struct SelectedFile {
    id: u64,
    name: String,
    data: Vec<u8>,
    mime_type: String,
}

#[derive(Clone, Debug)]
struct UploadResult {
    id: u64,
    name: String,
    url: String,
    size: usize,
}

#[component]
pub fn CodeRepoUpload(naddr: String) -> Element {
    let auth = auth_store::AUTH_STATE.read();
    let mut selected_files = use_signal(Vec::<SelectedFile>::new);
    let mut upload_results = use_signal(Vec::<UploadResult>::new);
    let mut uploading = use_signal(|| false);
    let mut total_batch_count = use_signal(|| 0usize);
    let mut current_file_index = use_signal(|| 0usize);
    let mut error_message = use_signal(|| None::<String>);
    let mut is_dragging = use_signal(|| false);
    let mut selected_server = use_signal(blossom_store::get_primary_server);
    let upload_progress = blossom_store::UPLOAD_PROGRESS.read();
    let repo = use_code_repo(&naddr, false);
    let mut copied_id = use_signal(|| None::<u64>);
    let next_file_id = use_signal(|| 0u64);
    let picker = use_file_picker();

    // Reset queue/results when navigating between repositories
    use_effect(use_reactive(&naddr, move |_| {
        selected_files.set(Vec::new());
        upload_results.set(Vec::new());
        error_message.set(None);
        copied_id.set(None);
        uploading.set(false);
        picker.clear();
    }));

    let repo_result = repo.loaded;

    if !auth.is_authenticated {
        return rsx! {
            CodeRepoShell {
                naddr: naddr.clone(),
                title: "Upload Files".to_string(),
                title_icon: Some(rsx! { icons::UploadIcon { class: "w-4 h-4".to_string() } }),
                ApiAuthRequiredState {
                    description: Some("Connect with your Nostr identity to upload files.".to_string()),
                    back_to: Some(Route::AddressViewer { address: naddr.clone() }),
                    back_label: "Back to Repository".to_string(),
                }
            }
        };
    }

    let (repo_name, is_owner) = match &*repo_result.read() {
        Some(Ok(r)) => (
            r.name.clone().unwrap_or_else(|| r.id.clone()),
            auth.pubkey
                .as_deref()
                .is_some_and(|pk| pk.eq_ignore_ascii_case(&r.pubkey)),
        ),
        _ => ("Repository".to_string(), false),
    };

    let push_picked = move |picked: PickedFile| {
        let mut next_file_id = next_file_id;
        let mut selected_files = selected_files;
        let id = *next_file_id.peek();
        next_file_id.set(id + 1);
        let mime_type = if picked.mime_type.is_empty() {
            "application/octet-stream".to_string()
        } else {
            picked.mime_type
        };
        selected_files.write().push(SelectedFile {
            id,
            name: picked.name,
            data: picked.bytes,
            mime_type,
        });
    };

    let handle_file_select = move |_evt: Event<FormData>| {
        error_message.set(None);
        picker.take_input_multiple(UPLOAD_FILE_SPEC, move |results| {
            let mut error_message = error_message;
            let mut errs = Vec::new();
            for res in results {
                match res {
                    Ok(file) => push_picked(file),
                    Err(e) => errs.push(e),
                }
            }
            if !errs.is_empty() {
                error_message.set(Some(errs.join("; ")));
            }
            picker.clear();
        });
    };

    let mut handle_remove_file = move |file_id: u64| {
        selected_files.write().retain(|f| f.id != file_id);
    };

    let handle_clear_all = move |_| {
        selected_files.write().clear();
        error_message.set(None);
        picker.clear();
    };

    let handle_upload = move |_| {
        let files_to_upload: Vec<SelectedFile> = selected_files.read().clone();
        if files_to_upload.is_empty() || *uploading.peek() {
            return;
        }
        let server_url = selected_server.read().clone();
        total_batch_count.set(files_to_upload.len());
        uploading.set(true);
        current_file_index.set(0);
        error_message.set(None);

        spawn(async move {
            for (i, file) in files_to_upload.into_iter().enumerate() {
                current_file_index.set(i);
                let file_id = file.id;
                let file_size = file.data.len();
                let file_name = file.name.clone();
                let target_server = blossom_store::upload_target_for_selection(&server_url);
                match blossom_store::upload_file(
                    file.data,
                    file.mime_type,
                    target_server,
                )
                .await
                {
                    Ok(url) => {
                        upload_results.write().push(UploadResult {
                            id: file_id,
                            name: file_name,
                            url,
                            size: file_size,
                        });
                        // Drain immediately so partial failure doesn't re-upload completed files
                        selected_files.write().retain(|f| f.id != file_id);
                    }
                    Err(e) => {
                        error_message.set(Some(format!("Failed to upload '{file_name}': {e}")));
                        break;
                    }
                }
            }
            if selected_files.peek().is_empty() {
                picker.clear();
            }
            uploading.set(false);
        });
    };

    let files_count = selected_files.read().len();
    let total_size: usize = selected_files.read().iter().map(|f| f.data.len()).sum();
    let has_results = !upload_results.read().is_empty();
    let files_plural = if files_count != 1 { "s" } else { "" };
    let total_size_display = format_size(total_size);
    let current_file_display = *current_file_index.read() + 1;
    let batch_total = (*total_batch_count.read()).max(1);

    rsx! {
        CodeRepoShell {
            naddr: naddr.clone(),
            title: "Upload Files".to_string(),
            subtitle: Some(repo_name.clone()),
            title_icon: Some(rsx! { icons::UploadIcon { class: "w-4 h-4".to_string() } }),
            is_owner,
            max_width: "max-w-3xl".to_string(),

            div { class: "space-y-6",
                if let Some(error) = error_message.read().as_ref() {
                    div { class: "p-3.5 bg-destructive/10 border border-destructive/20 rounded-xl text-destructive text-sm",
                        "{error}"
                    }
                }

                // Drop zone / cross-platform file picker
                if !*uploading.read() {
                    div {
                        class: if *is_dragging.read() {
                            "border-2 border-dashed rounded-2xl p-10 text-center transition cursor-pointer border-primary bg-primary/5"
                        } else {
                            "border-2 border-dashed rounded-2xl p-10 text-center transition cursor-pointer border-border hover:border-primary/60 bg-card/50"
                        },
                        ondragover: move |e| {
                            e.prevent_default();
                            is_dragging.set(true);
                        },
                        ondragenter: move |e| {
                            e.prevent_default();
                            is_dragging.set(true);
                        },
                        ondragleave: move |_| {
                            is_dragging.set(false);
                        },
                        ondrop: move |evt: Event<DragData>| async move {
                            evt.prevent_default();
                            is_dragging.set(false);
                            let files = evt.files();
                            if files.is_empty() {
                                return;
                            }
                            let mut failed_names: Vec<String> = Vec::new();
                            for file in files {
                                let name = file.name();
                                let mime_type = file
                                    .content_type()
                                    .unwrap_or_else(|| "application/octet-stream".to_string());
                                match file.read_bytes().await {
                                    Ok(bytes) => {
                                        if bytes.len() > MAX_FILE_SIZE {
                                            failed_names.push(format!(
                                                "{name} ({:.1} MB exceeds {} MB limit)",
                                                bytes.len() as f64 / 1_000_000.0,
                                                MAX_FILE_SIZE / 1_000_000,
                                            ));
                                        } else {
                                            push_picked(PickedFile {
                                                name,
                                                bytes: bytes.to_vec(),
                                                mime_type,
                                            });
                                        }
                                    }
                                    Err(_) => failed_names.push(name),
                                }
                            }
                            if !failed_names.is_empty() {
                                error_message.set(Some(format!(
                                    "Failed to read: {}",
                                    failed_names.join(", ")
                                )));
                            } else {
                                error_message.set(None);
                            }
                        },
                        onclick: move |_| {
                            picker.pick(UPLOAD_FILE_SPEC, move |res| {
                                let mut error_message = error_message;
                                match res {
                                    Ok(file) => {
                                        error_message.set(None);
                                        push_picked(file);
                                    }
                                    Err(e) => error_message.set(Some(e)),
                                }
                            });
                        },
                        div { class: "w-14 h-14 mx-auto mb-3 rounded-full bg-muted flex items-center justify-center",
                            icons::UploadIcon { class: "w-7 h-7 text-muted-foreground".to_string() }
                        }
                        if *is_dragging.read() {
                            h3 { class: "text-base font-semibold mb-1 text-primary", "Drop files here" }
                        } else {
                            h3 { class: "text-base font-semibold mb-1", "Drag & drop files or click to browse" }
                        }
                        p { class: "text-muted-foreground text-xs", "All file types supported · up to 50 MB each" }
                        input {
                            id: "{picker.input_id()}",
                            class: "hidden",
                            r#type: "file",
                            accept: "*/*",
                            multiple: true,
                            onchange: handle_file_select,
                            onclick: move |e| e.stop_propagation(),
                        }
                    }
                }

                // Selected files list
                if files_count > 0 && !*uploading.read() {
                    div { class: "rounded-2xl bg-card border border-border/60 overflow-hidden",
                        div { class: "px-4 py-3 border-b border-border flex items-center justify-between",
                            p { class: "text-sm font-medium",
                                "{files_count} file{files_plural} selected "
                                span { class: "text-muted-foreground text-xs", "({total_size_display})" }
                            }
                            button {
                                r#type: "button",
                                class: "text-xs text-destructive hover:underline cursor-pointer",
                                onclick: handle_clear_all,
                                "Clear all"
                            }
                        }
                        div { class: "divide-y divide-border/60",
                            for file in selected_files.read().iter() {
                                {
                                    let file_id = file.id;
                                    let file_name = file.name.clone();
                                    let file_size_display = format_size(file.data.len());
                                    let file_ext = get_file_extension(&file_name);
                                    let file_type = file.mime_type.clone();
                                    rsx! {
                                        div { key: "{file_id}", class: "p-3 flex items-center gap-3",
                                            div { class: "w-8 h-8 rounded-lg bg-muted flex items-center justify-center shrink-0",
                                                span { class: "text-[11px] text-muted-foreground font-mono", "{file_ext}" }
                                            }
                                            div { class: "flex-1 min-w-0",
                                                p { class: "text-sm font-medium truncate", "{file_name}" }
                                                p { class: "text-xs text-muted-foreground",
                                                    "{file_size_display} · {file_type}"
                                                }
                                            }
                                            button {
                                                r#type: "button",
                                                class: "p-1.5 text-muted-foreground hover:text-destructive hover:bg-accent rounded-lg transition cursor-pointer",
                                                aria_label: "Remove file",
                                                onclick: move |_| handle_remove_file(file_id),
                                                icons::CloseIcon { class: "w-4 h-4".to_string() }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }

                    // Server selector
                    div { class: "space-y-1.5",
                        label { class: "block text-xs font-medium text-muted-foreground", "Upload destination (Blossom)" }
                        select {
                            class: "w-full px-3.5 py-2.5 bg-card border border-border rounded-xl text-sm focus:outline-hidden focus:ring-2 focus:ring-primary/50",
                            onchange: move |evt| selected_server.set(evt.value()),
                            {
                                let servers = blossom_store::get_servers();
                                let current_server = selected_server.read().clone();
                                rsx! {
                                    for server in servers.iter() {
                                        option {
                                            key: "{server}",
                                            value: "{server}",
                                            selected: *server == current_server,
                                            "{display_server_url(server)}"
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Upload button / progress
                if files_count > 0 || *uploading.read() {
                    if *uploading.read() {
                        div { class: "rounded-2xl bg-card border border-border/60 p-4 space-y-3",
                            div { class: "flex items-center gap-3",
                                icons::SpinnerIcon { class: "w-5 h-5 animate-spin text-primary shrink-0".to_string() }
                                p { class: "text-sm font-medium",
                                    "Uploading file {current_file_display} of {batch_total}…"
                                }
                            }
                            if let Some(progress) = *upload_progress {
                                div { class: "w-full bg-muted rounded-full h-2 overflow-hidden",
                                    div {
                                        class: "bg-primary h-2 rounded-full transition-all duration-300",
                                        style: "width: {progress}%",
                                    }
                                }
                                p { class: "text-xs text-muted-foreground text-right tabular-nums", "{progress:.0}%" }
                            }
                        }
                    } else {
                        button {
                            r#type: "button",
                            class: "w-full px-4 py-2.5 bg-primary text-primary-foreground rounded-xl hover:bg-primary/90 transition font-semibold text-sm flex items-center justify-center gap-2 cursor-pointer",
                            onclick: handle_upload,
                            icons::UploadIcon { class: "w-4 h-4".to_string() }
                            "Upload {files_count} File{files_plural}"
                        }
                    }
                }

                // Uploaded results
                if has_results {
                    div { class: "space-y-2.5",
                        h3 { class: "text-sm font-semibold flex items-center gap-2",
                            icons::CheckCircleIcon { class: "w-4 h-4 text-emerald-500".to_string() }
                            "Uploaded Files"
                        }
                        div { class: "rounded-2xl bg-emerald-500/10 border border-emerald-500/20 divide-y divide-emerald-500/15",
                            for result in upload_results.read().iter() {
                                {
                                    let res_id = result.id;
                                    let res_name = result.name.clone();
                                    let res_url = result.url.clone();
                                    let size_display = format_size(result.size);
                                    let is_copied = *copied_id.read() == Some(res_id);
                                    rsx! {
                                        div { key: "{res_id}", class: "p-3.5 space-y-1.5",
                                            div { class: "flex items-center justify-between gap-2",
                                                div { class: "min-w-0",
                                                    p { class: "text-sm font-medium text-emerald-700 dark:text-emerald-300 truncate", "{res_name}" }
                                                    p { class: "text-xs text-muted-foreground", "{size_display}" }
                                                }
                                                button {
                                                    r#type: "button",
                                                    class: if is_copied {
                                                        "px-3 py-1 text-xs rounded-lg bg-emerald-500/20 text-emerald-700 dark:text-emerald-300 shrink-0 cursor-pointer"
                                                    } else {
                                                        "px-3 py-1 text-xs rounded-lg bg-card border border-border hover:bg-accent text-foreground shrink-0 cursor-pointer"
                                                    },
                                                    onclick: {
                                                        let url = res_url.clone();
                                                        move |_| {
                                                            let url = url.clone();
                                                            spawn(async move {
                                                                if copy_to_clipboard(&url).await.is_ok() {
                                                                    copied_id.set(Some(res_id));
                                                                    crate::platform::timer::sleep_ms(2000).await;
                                                                    if *copied_id.peek() == Some(res_id) {
                                                                        copied_id.set(None);
                                                                    }
                                                                }
                                                            });
                                                        }
                                                    },
                                                    if is_copied { "Copied!" } else { "Copy URL" }
                                                }
                                            }
                                            p { class: "text-xs text-muted-foreground font-mono break-all select-all",
                                                "{res_url}"
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Blossom info card
                div { class: "p-4 bg-primary/5 rounded-2xl border border-primary/15 flex items-start gap-3",
                    div { class: "w-8 h-8 rounded-lg bg-primary/10 text-primary flex items-center justify-center shrink-0",
                        icons::InfoCircleIcon { class: "w-4 h-4".to_string() }
                    }
                    p { class: "text-xs sm:text-sm text-muted-foreground",
                        span { class: "font-semibold text-foreground", "Blossom File Storage — " }
                        "Files are uploaded to your Blossom server and can be linked directly inside issues, pull requests, releases, and README files."
                    }
                }
            }
        }
    }
}

fn format_size(bytes: usize) -> String {
    const KB: usize = 1024;
    const MB: usize = KB * 1024;
    const GB: usize = MB * 1024;
    if bytes >= GB {
        format!("{:.2} GB", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.2} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    } else {
        format!("{bytes} B")
    }
}

fn get_file_extension(name: &str) -> String {
    match name.rfind('.') {
        Some(pos) if pos > 0 && pos < name.len() - 1 => {
            let ext = &name[pos + 1..];
            ext.chars().take(4).collect::<String>().to_uppercase()
        }
        _ => "FILE".to_string(),
    }
}
