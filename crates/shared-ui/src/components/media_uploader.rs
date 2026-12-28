//! The media upload button: pick a file, choose the server and (for a
//! picture) how far to compress it, and upload it to Blossom.

use crate::components::icons::{AlertTriangleIcon, FlowerIcon, UploadIcon, XIcon};
use crate::components::{BlossomLibraryPicker, BlossomServerSelect};
use crate::hooks::{use_file_picker, FilePicked, FileSpec, PickedFile};
use crate::stores::{auth_store, blossom_store};
use crate::utils::format::format_bytes;
use crate::utils::media::mime_type_from_filename;
use dioxus::html::HasFileData;
use dioxus::prelude::*;

const DEFAULT_MAX_UPLOAD_BYTES: usize = 10 * 1024 * 1024;

#[derive(Props, Clone, PartialEq)]
pub struct MediaUploaderProps {
    /// Called with the uploaded file's URL.
    pub on_upload: EventHandler<String>,
    /// The upload button's label.
    #[props(default = "Upload Media".to_string())]
    pub button_label: String,
    /// Whether to show the server selector.
    #[props(default = true)]
    pub show_server_selector: bool,
    /// What the picker offers: a file input's `accept` (`"image/*"`,
    /// `".gif"`), anything by default.
    #[props(default = "*/*")]
    pub accept: &'static str,
    /// The largest file taken, in bytes. Raise it where larger files belong
    /// (music: 100 MB).
    #[props(default = DEFAULT_MAX_UPLOAD_BYTES)]
    pub max_bytes: usize,
    /// Offer an inline "From Blossom Library" tab alongside new uploads.
    #[props(default = true)]
    pub show_library_picker: bool,
    /// Optional pre-staged local file (e.g. from an OS share intent). Shown in
    /// the upload confirmation card without auto-uploading silently.
    #[props(default)]
    pub initial_file: Option<PickedFile>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum UploaderSource {
    Upload,
    Library,
}

#[component]
pub fn MediaUploader(props: MediaUploaderProps) -> Element {
    let mut source_tab = use_signal(|| UploaderSource::Upload);
    let mut drag_over = use_signal(|| false);
    let initial_file_seed = props.initial_file.clone();
    let mut selected_file = use_signal(move || initial_file_seed);
    let mut quality = use_signal(|| 80u8);
    let mut uploading = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let upload_progress = blossom_store::UPLOAD_PROGRESS.read();
    let selected_server = use_signal(blossom_store::get_primary_server);
    let show_server_selector = props.show_server_selector;
    let spec = FileSpec {
        accept: props.accept,
        max_bytes: props.max_bytes,
    };
    let picker = use_file_picker();

    // What comes back from the picker, by either way it was opened.
    // Both handlers write their signals through their own copies of them, so
    // each is a plain `Fn` closure.
    let picked = move |answer: FilePicked| {
        let mut selected_file = selected_file;
        let mut error = error;
        match answer {
            Ok(file) => {
                log::info!("File selected: {} ({} bytes)", file.name, file.bytes.len());
                selected_file.set(Some(file));
            }
            Err(reason) => {
                log::error!("Failed to read file: {reason}");
                error.set(Some(format!("Failed to read file: {reason}")));
            }
        }
    };
    let handle_upload = move |_| {
        if let Some(file) = selected_file.read().clone() {
            let quality_val = *quality.read();
            let on_upload = props.on_upload;
            let server_url = selected_server.read().clone();
            let is_image = file.mime_type.starts_with("image/");
            uploading.set(true);
            error.set(None);
            spawn(async move {
                let PickedFile {
                    bytes, mime_type, ..
                } = file;
                let explicit_server = blossom_store::upload_target_for_selection(&server_url);
                let result = if is_image {
                    blossom_store::upload_image_with_meta(
                        bytes,
                        mime_type,
                        quality_val,
                        explicit_server,
                    )
                    .await
                } else {
                    blossom_store::upload_file_with_meta(bytes, mime_type, explicit_server).await
                };
                match result {
                    Ok(meta) => {
                        let url = meta.url.clone();
                        log::info!("Upload successful: {}", url);
                        // NIP-92: remember the descriptor metadata so the
                        // publish path can attach an `imeta` tag for this URL.
                        crate::stores::media::imeta::register_attachment(meta.into());
                        on_upload.call(url);
                        selected_file.set(None);
                        uploading.set(false);
                        picker.clear();
                    }
                    Err(e) => {
                        log::error!("Upload failed: {}", e);
                        error.set(Some(e));
                        uploading.set(false);
                    }
                }
            });
        }
    };
    let handle_clear = move |_| {
        selected_file.set(None);
        error.set(None);
        picker.clear();
    };
    let quality_label = match *quality.read() {
        100 => "Original (No Compression)",
        80..=99 => "High Quality",
        50..=79 => "Medium Quality",
        _ => "Low Quality (Smaller Size)",
    };
    let show_library_toggle = props.show_library_picker && auth_store::is_authenticated();
    let on_upload_library = props.on_upload;
    rsx! {
        div { class: "space-y-3",
            if show_library_toggle && selected_file.read().is_none() {
                div { class: "grid grid-cols-2 gap-1 p-1 rounded-xl bg-muted/60 border border-border",
                    button {
                        r#type: "button",
                        class: if *source_tab.read() == UploaderSource::Upload {
                            "inline-flex items-center justify-center gap-1.5 py-1.5 rounded-lg bg-background text-foreground shadow-xs text-xs font-semibold cursor-pointer"
                        } else {
                            "inline-flex items-center justify-center gap-1.5 py-1.5 rounded-lg text-muted-foreground hover:text-foreground text-xs font-medium cursor-pointer"
                        },
                        onclick: move |_| source_tab.set(UploaderSource::Upload),
                        UploadIcon { class: "w-3.5 h-3.5".to_string() }
                        "Upload New"
                    }
                    button {
                        r#type: "button",
                        class: if *source_tab.read() == UploaderSource::Library {
                            "inline-flex items-center justify-center gap-1.5 py-1.5 rounded-lg bg-background text-foreground shadow-xs text-xs font-semibold cursor-pointer"
                        } else {
                            "inline-flex items-center justify-center gap-1.5 py-1.5 rounded-lg text-muted-foreground hover:text-foreground text-xs font-medium cursor-pointer"
                        },
                        onclick: move |_| source_tab.set(UploaderSource::Library),
                        FlowerIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                        "From Blossom Library"
                    }
                }
            }
            if show_library_toggle && *source_tab.read() == UploaderSource::Library && selected_file.read().is_none() {
                BlossomLibraryPicker {
                    accept: props.accept,
                    on_select: move |url: String| {
                        on_upload_library.call(url);
                    },
                }
            } else if selected_file.read().is_none() {
                div {
                    class: "flex items-center justify-center w-full",
                    ondragover: move |evt| {
                        evt.prevent_default();
                        drag_over.set(true);
                    },
                    ondragleave: move |_| drag_over.set(false),
                    ondrop: move |evt: Event<DragData>| async move {
                        evt.prevent_default();
                        drag_over.set(false);
                        if let Some(file) = evt.files().into_iter().next() {
                            let name = file.name();
                            match file.read_bytes().await {
                                Ok(bytes) => {
                                    let mime = file
                                        .content_type()
                                        .filter(|m| !m.is_empty())
                                        .unwrap_or_else(|| mime_type_from_filename(&name).to_string());
                                    if bytes.len() > spec.max_bytes {
                                        error.set(Some(format!(
                                            "File too large: {} (max {})",
                                            format_bytes(bytes.len()),
                                            format_bytes(spec.max_bytes)
                                        )));
                                    } else {
                                        selected_file.set(Some(PickedFile {
                                            name,
                                            bytes: bytes.to_vec(),
                                            mime_type: mime,
                                        }));
                                        error.set(None);
                                    }
                                }
                                Err(e) => error.set(Some(format!("Failed to read dropped file: {e}"))),
                            }
                        }
                    },
                    // Off the web the platform's own picker opens; on the web the
                    // label stands in for the page's file input below.
                    if cfg!(any(feature = "mobile_platform", feature = "desktop")) {
                        button {
                            r#type: "button",
                            class: if *drag_over.read() {
                                "flex flex-col items-center justify-center w-full py-7 px-4 border-2 border-primary border-dashed rounded-2xl bg-primary/10 transition cursor-pointer"
                            } else {
                                "flex flex-col items-center justify-center w-full py-7 px-4 border-2 border-border border-dashed rounded-2xl bg-background/60 hover:bg-muted/50 hover:border-blue-500/50 transition cursor-pointer"
                            },
                            onclick: move |_| picker.pick(spec, picked),
                            div { class: "flex flex-col items-center justify-center gap-2",
                                span { class: "w-11 h-11 rounded-full nb-orb-surface text-blue-500 flex items-center justify-center",
                                    UploadIcon { class: "w-5 h-5".to_string() }
                                }
                                p { class: "text-sm text-muted-foreground",
                                    if cfg!(feature = "mobile_platform") {
                                        span { class: "font-semibold text-foreground", "Tap to upload" }
                                    } else {
                                        span { class: "font-semibold text-foreground", "Click to upload" }
                                        " or drag and drop"
                                    }
                                }
                                p { class: "text-xs text-muted-foreground",
                                    "Uploads to your Blossom server with NIP-92 metadata"
                                }
                            }
                        }
                    } else {
                        label {
                            class: if *drag_over.read() {
                                "flex flex-col items-center justify-center w-full py-7 px-4 border-2 border-primary border-dashed rounded-2xl cursor-pointer bg-primary/10 transition"
                            } else {
                                "flex flex-col items-center justify-center w-full py-7 px-4 border-2 border-border border-dashed rounded-2xl cursor-pointer bg-background/60 hover:bg-muted/50 hover:border-blue-500/50 transition"
                            },
                            div { class: "flex flex-col items-center justify-center gap-2",
                                span { class: "w-11 h-11 rounded-full nb-orb-surface text-blue-500 flex items-center justify-center",
                                    UploadIcon { class: "w-5 h-5".to_string() }
                                }
                                p { class: "text-sm text-muted-foreground",
                                    span { class: "font-semibold text-foreground", "Click to upload" }
                                    " or drag and drop"
                                }
                                p { class: "text-xs text-muted-foreground",
                                    "Uploads to your Blossom server with NIP-92 metadata"
                                }
                            }
                            input {
                                id: "{picker.input_id()}",
                                class: "hidden",
                                r#type: "file",
                                accept: "{spec.accept}",
                                onchange: move |_| picker.take_input(spec, picked),
                            }
                        }
                    }
                }
            } else {
                if let Some(file) = selected_file.read().as_ref() {
                    div { class: "p-4 bg-card border border-border rounded-2xl space-y-3",
                        div { class: "flex items-center justify-between gap-2",
                            div { class: "min-w-0",
                                p { class: "text-sm font-medium text-foreground truncate",
                                    "{file.name}"
                                }
                                p { class: "text-xs text-muted-foreground",
                                    "{format_bytes(file.bytes.len())}"
                                }
                            }
                            button {
                                r#type: "button",
                                class: "inline-flex items-center gap-1 px-2.5 py-1 rounded-full text-xs font-medium text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer shrink-0",
                                onclick: handle_clear,
                                XIcon { class: "w-3.5 h-3.5".to_string() }
                                "Remove"
                            }
                        }
                        if blossom_store::is_image_compressible(&file.mime_type) {
                            div { class: "space-y-2",
                                label { class: "block text-sm font-medium text-foreground",
                                    "Quality: {quality}% ({quality_label})"
                                }
                                input {
                                    class: "w-full h-2 bg-muted rounded-lg appearance-none cursor-pointer",
                                    r#type: "range",
                                    min: "10",
                                    max: "100",
                                    step: "10",
                                    value: "{quality}",
                                    oninput: move |evt| {
                                        if let Ok(val) = evt.value().parse::<u8>() {
                                            quality.set(val);
                                        }
                                    },
                                }
                                div { class: "flex justify-between text-xs text-muted-foreground",
                                    span { "Small" }
                                    span { "Original" }
                                }
                            }
                        }
                        if show_server_selector {
                            BlossomServerSelect {
                                selected: selected_server,
                                label: Some("Upload to".to_string()),
                                disabled: *uploading.read(),
                            }
                        }
                        button {
                            r#type: "button",
                            class: "w-full px-4 py-2.5 rounded-full text-sm font-semibold text-white bg-gradient-to-br from-blue-500 to-blue-600 hover:from-blue-600 hover:to-blue-700 shadow-sm shadow-blue-500/25 disabled:opacity-50 transition cursor-pointer",
                            disabled: *uploading.read(),
                            onclick: handle_upload,
                            if *uploading.read() {
                                if let Some(progress) = *upload_progress {
                                    "Uploading… {progress:.0}%"
                                } else {
                                    "Uploading…"
                                }
                            } else {
                                "{props.button_label}"
                            }
                        }
                    }
                }
            }
            if let Some(err) = error.read().as_ref() {
                div { class: "p-3 rounded-xl bg-destructive/10 border border-destructive/25 text-destructive text-sm flex items-center gap-2",
                    AlertTriangleIcon { class: "w-4 h-4 shrink-0".to_string() }
                    span { "{err}" }
                }
            }
        }
    }
}
