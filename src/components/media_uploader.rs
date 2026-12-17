//! The media upload button: pick a file, choose the server and (for a
//! picture) how far to compress it, and upload it to Blossom.

use crate::components::BlossomServerSelect;
use crate::hooks::{use_file_picker, FilePicked, FileSpec, PickedFile};
use crate::stores::blossom_store;
use crate::utils::format::format_bytes;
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
}

#[component]
pub fn MediaUploader(props: MediaUploaderProps) -> Element {
    let mut selected_file = use_signal(|| None::<PickedFile>);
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
                // Pass `None` when using the preferred primary server so
                // uploads automatically fall back across configured BUD-03
                // servers and respect opt-in BUD-04 backup mirroring.
                let explicit_server = if server_url == blossom_store::get_primary_server() {
                    None
                } else {
                    Some(server_url)
                };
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
    rsx! {
        div { class: "space-y-3",
            if selected_file.read().is_none() {
                div { class: "flex items-center justify-center w-full",
                    // Off the web the platform's own picker opens; on the web the
                    // label stands in for the page's file input below.
                    if cfg!(any(feature = "mobile_platform", feature = "desktop")) {
                        button {
                            r#type: "button",
                            class: "flex flex-col items-center justify-center w-full h-32 border-2 border-border border-dashed rounded-lg bg-background hover:bg-muted transition",
                            onclick: move |_| picker.pick(spec, picked),
                            div { class: "flex flex-col items-center justify-center pt-5 pb-6",
                                span { class: "text-4xl mb-2", "📎" }
                                p { class: "mb-2 text-sm text-muted-foreground",
                                    if cfg!(feature = "mobile_platform") {
                                        span { class: "font-semibold", "Tap to upload" }
                                    } else {
                                        span { class: "font-semibold text-foreground", "Click to upload" }
                                        " from your device"
                                    }
                                }
                                p { class: "text-xs text-muted-foreground",
                                    "Any file type (images, video, audio, documents, etc.)"
                                }
                            }
                        }
                    } else {
                        label { class: "flex flex-col items-center justify-center w-full h-32 border-2 border-border border-dashed rounded-lg cursor-pointer bg-background hover:bg-muted transition",
                            div { class: "flex flex-col items-center justify-center pt-5 pb-6",
                                span { class: "text-4xl mb-2", "📎" }
                                p { class: "mb-2 text-sm text-muted-foreground",
                                    span { class: "font-semibold text-foreground", "Click to upload" }
                                    " or drag and drop"
                                }
                                p { class: "text-xs text-muted-foreground",
                                    "Any file type (images, video, audio, documents, etc.)"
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
                    div { class: "p-4 bg-card border border-border rounded-lg space-y-3",
                        div { class: "flex items-center justify-between",
                            div {
                                p { class: "text-sm font-medium text-foreground",
                                    "{file.name}"
                                }
                                p { class: "text-xs text-muted-foreground",
                                    "{format_bytes(file.bytes.len())}"
                                }
                            }
                            button {
                                r#type: "button",
                                class: "px-3 py-1 text-sm text-muted-foreground hover:text-foreground transition",
                                onclick: handle_clear,
                                "✕ Remove"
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
                            class: "w-full px-4 py-2 bg-primary text-primary-foreground hover:opacity-90 disabled:opacity-50 rounded-lg font-medium transition",
                            disabled: *uploading.read(),
                            onclick: handle_upload,
                            if *uploading.read() {
                                if let Some(progress) = *upload_progress {
                                    "Uploading... {progress:.0}%"
                                } else {
                                    "Uploading..."
                                }
                            } else {
                                "{props.button_label}"
                            }
                        }
                    }
                }
            }
            if let Some(err) = error.read().as_ref() {
                div { class: "p-3 bg-destructive/10 text-destructive rounded-lg text-sm",
                    "❌ {err}"
                }
            }
        }
    }
}
