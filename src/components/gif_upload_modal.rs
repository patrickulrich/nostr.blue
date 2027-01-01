//! GIF Upload Modal Component
//!
//! Modal dialog for uploading GIFs to Nostr via NIP-96 or Blossom.
use crate::components::icons::{CheckCircleIcon, FilmIcon, UploadIcon, XIcon};
use crate::components::BlossomServerSelect;
use crate::hooks::{use_file_picker, FilePicked, FileSpec, PickedFile};
use crate::stores::{blossom_store, gif_store, nip96_store};
use crate::utils::format::format_bytes;
use dioxus::prelude::*;
use crate::hooks::use_stale_guard::use_stale_guard;
use crate::components::modal::DialogTitle;
use crate::components::Modal;
use crate::components::modal::ModalSize;
#[derive(Props, Clone, PartialEq)]
pub struct GifUploadModalProps {
    /// Signal to control modal visibility
    pub show: Signal<bool>,
    /// Optional callback when upload completes successfully
    #[props(default)]
    pub on_upload: Option<EventHandler<gif_store::GifMetadata>>,
}
/// Upload server options
#[derive(Clone, PartialEq)]
enum UploadServer {
    #[cfg_attr(not(feature = "web"), allow(dead_code))]
    NostrBuild,
    Blossom,
}

const MAX_GIF_UPLOAD_BYTES: usize = 21 * 1024 * 1024;

/// A GIF, by what the picker is told and by size.
const GIF_SPEC: FileSpec = FileSpec {
    accept: "image/gif,.gif",
    max_bytes: MAX_GIF_UPLOAD_BYTES,
};
#[component]
pub fn GifUploadModal(props: GifUploadModalProps) -> Element {
    let open = use_signal(|| true);
    let mut show = props.show;
    // The file, and its preview's object URL (on the web).
    let mut selected_file = use_signal(|| None::<(PickedFile, Option<String>)>);
    let mut caption = use_signal(String::new);
    let mut upload_server = use_signal(|| {
        #[cfg(feature = "web")]
        {
            UploadServer::NostrBuild
        }
        #[cfg(not(feature = "web"))]
        {
            UploadServer::Blossom
        }
    });
    let selected_blossom_server = use_signal(blossom_store::get_primary_server);
    let mut uploading = use_signal(|| false);
    let mut error = use_signal(|| None::<String>);
    let mut success = use_signal(|| false);
    let mut current_upload_id = use_signal(|| None::<uuid::Uuid>);
    let upload_session_token = use_stale_guard();
    let progress = use_memo(move || match *upload_server.read() {
        UploadServer::NostrBuild => *nip96_store::NIP96_UPLOAD_PROGRESS.read(),
        UploadServer::Blossom => *blossom_store::UPLOAD_PROGRESS.read(),
    });
    let picker = use_file_picker();
    let close_modal = move |_| {
        if *uploading.peek() {
            return;
        }
        upload_session_token.bump();
        uploading.set(false);
        current_upload_id.set(None);
        show.set(false);
                release_preview_url(&selected_file.read());
        selected_file.set(None);
        caption.set(String::new());
        error.set(None);
        success.set(false);
        picker.clear();
    };
    // A file comes back from the picker (by either way it was opened): it has
    // to be a GIF, by its first bytes and by what it is called.
    let picked = move |answer: FilePicked| {
        let session_token = upload_session_token.bump();
        spawn(async move {
            let mut selected_file = selected_file;
            let mut error = error;
            let verdict = match answer {
                Ok(file) => {
                    let PickedFile {
                        name,
                        bytes,
                        mime_type,
                    } = file;
                    if bytes.len() < 6 || (&bytes[..6] != b"GIF87a" && &bytes[..6] != b"GIF89a") {
                        Err("Invalid GIF file. Please select a valid GIF.".to_string())
                    } else if !mime_type.contains("gif") && !name.to_lowercase().ends_with(".gif") {
                        Err("Please select a GIF file".to_string())
                    } else {
                        Ok(PickedFile {
                            name,
                            bytes,
                            mime_type: "image/gif".to_string(),
                        })
                    }
                }
                Err(reason) => Err(format!("Failed to read file: {reason}")),
            };
            if upload_session_token.current() != session_token {
                return;
            }
            match verdict {
                Ok(file) => {
                    log::info!("Selected GIF: {} ({} bytes)", file.name, file.bytes.len());
                    error.set(None);
                    release_preview_url(&selected_file.read());
                    let preview_url = crate::platform::download::create_object_url(&file.bytes, &file.mime_type);
                    selected_file.set(Some((file, preview_url)));
                }
                Err(message) => {
                    log::error!("{}", message);
                    error.set(Some(message));
                }
            }
        });
    };
    let handle_upload = {
        let on_upload = props.on_upload;
        move |_| {
            if *uploading.peek() {
                return;
            }
            let file_data = selected_file.read().clone();
            let caption_text = caption.read().clone();
            let server = upload_server.read().clone();
            let blossom_server = selected_blossom_server.read().clone();
            let on_upload = on_upload;
            if file_data.is_none() {
                error.set(Some("Please select a file first".to_string()));
                return;
            }
            if caption_text.trim().is_empty() {
                error.set(Some("Please enter a caption/description".to_string()));
                return;
            }
            let (file, _) = file_data.expect("checked above");
            let PickedFile {
                bytes: data,
                mime_type,
                ..
            } = file;
            let file_size = data.len();
            let session_token = upload_session_token.current();
            uploading.set(true);
            error.set(None);
            spawn(async move {
                use sha2::{Digest, Sha256};
                // Local hash is only a fallback for NIP-96 servers that do
                // not report one; the Blossom arm always uses the server's
                // descriptor values (see below).
                let mut hasher = Sha256::new();
                hasher.update(&data);
                let file_hash = hex::encode(hasher.finalize());
                // Normalized upload outcome: server-reported values win over
                // locally computed ones (PR #382 — a BUD-05 /media server may
                // re-encode the GIF, making the local hash/size wrong).
                struct UploadedGif {
                    url: String,
                    hash: String,
                    size: Option<u64>,
                    dimensions: Option<(u32, u32)>,
                }
                let upload_result = match server {
                    UploadServer::NostrBuild => nip96_store::upload_to_nip96(
                        data,
                        mime_type.clone(),
                        caption_text.clone(),
                        caption_text.clone(),
                    )
                    .await
                    .map(|metadata| UploadedGif {
                        url: metadata.url,
                        hash: metadata.original_hash.unwrap_or_else(|| file_hash.clone()),
                        size: Some(file_size as u64),
                        dimensions: metadata.dimensions,
                    }),
                    UploadServer::Blossom => blossom_store::upload_image_with_meta(
                        data,
                        mime_type.clone(),
                        100,
                        Some(blossom_server.clone()),
                    )
                    .await
                    .map(|meta| {
                        // The server descriptor is authoritative on every
                        // pipeline path: Dedupe synthesizes it from the local
                        // bytes, Upload is validated bit-exact (BUD-02), and
                        // Media describes the optimized blob. Publishing the
                        // local hash/size on the Media path would point the
                        // GIF event at bytes that were never stored.
                        UploadedGif {
                            url: meta.url,
                            hash: meta.sha256,
                            size: Some(meta.size),
                            dimensions: meta
                                .dim
                                .or_else(|| blossom_store::dim_from_nip94(&meta.nip94)),
                        }
                    }),
                };
                match upload_result {
                    Ok(uploaded) => {
                        if upload_session_token.current() != session_token {
                            return;
                        }
                        log::info!("File uploaded successfully: {}", uploaded.url);
                        match gif_store::publish_gif_event(
                            uploaded.url.clone(),
                            "image/gif".to_string(),
                            uploaded.hash.clone(),
                            caption_text.clone(),
                            uploaded.size.and_then(|s| usize::try_from(s).ok()),
                            uploaded.dimensions,
                        )
                        .await
                        {
                            Ok(event_id) => {
                                if upload_session_token.current() != session_token {
                                    return;
                                }
                                log::info!("GIF event published: {}", event_id);
                                success.set(true);
                                uploading.set(false);
                                let gif_metadata = gif_store::GifMetadata {
                                    url: uploaded.url.clone(),
                                    thumbnail: None,
                                    dimensions: uploaded
                                        .dimensions
                                        .map(|(w, h)| (w as u64, h as u64)),
                                    size: uploaded.size.and_then(|s| usize::try_from(s).ok()),
                                    blurhash: None,
                                    alt: Some(caption_text.clone()),
                                    summary: Some(caption_text.clone()),
                                    description: Some(caption_text),
                                    created_at: nostr::types::time::Timestamp::from(
                                        crate::platform::timestamp::now_secs(),
                                    ),
                                };
                                gif_store::add_recent_gif(gif_metadata.clone());
                                if let Some(handler) = on_upload {
                                    handler.call(gif_metadata);
                                }
                                let upload_id = uuid::Uuid::new_v4();
                                current_upload_id.set(Some(upload_id));
                                spawn(async move {
                                    crate::platform::timer::sleep_ms(2000).await;
                                    if upload_session_token.current() != session_token {
                                        return;
                                    }
                                    if current_upload_id.peek().as_ref() != Some(&upload_id) {
                                        return;
                                    }
                                    release_preview_url(&selected_file.read());
                                    show.set(false);
                                    uploading.set(false);
                                    selected_file.set(None);
                                    caption.set(String::new());
                                    success.set(false);
                                    current_upload_id.set(None);
                                });
                            }
                            Err(e) => {
                                if upload_session_token.current() != session_token {
                                    return;
                                }
                                log::error!("Failed to publish GIF event: {}", e);
                                error.set(Some(format!(
                                    "Upload succeeded but failed to publish: {}",
                                    e
                                )));
                                uploading.set(false);
                            }
                        }
                    }
                    Err(e) => {
                        if upload_session_token.current() != session_token {
                            return;
                        }
                        log::error!("Upload failed: {}", e);
                        error.set(Some(e));
                        uploading.set(false);
                    }
                }
            });
        }
    };
    let handle_clear = move |_| {
        upload_session_token.bump();
        uploading.set(false);
        current_upload_id.set(None);
        success.set(false);
                release_preview_url(&selected_file.read());
        selected_file.set(None);
        error.set(None);
        picker.clear();
    };
    if !*show.read() {
        return rsx! {
            div {}
        };
    }
    rsx! {
        Modal {
            open: open,
            size: ModalSize::Lg,
            class: "max-h-[90vh] overflow-y-auto scrollbar-styled mx-4".to_string(),
            on_close: move |_| {
                if *uploading.peek() {
                    return;
                }
                upload_session_token.bump();
                uploading.set(false);
                current_upload_id.set(None);
                show.set(false);
                release_preview_url(&selected_file.read());
                selected_file.set(None);
                caption.set(String::new());
                error.set(None);
                success.set(false);
                picker.clear();
            },
            div { class: "flex items-center justify-between p-4 border-b border-border",
                DialogTitle { class: "text-lg font-bold text-foreground flex items-center gap-2",
                    FilmIcon { class: "w-5 h-5 text-blue-500".to_string() }
                    "Upload GIF"
                }
                button {
                    r#type: "button",
                    aria_label: "Close",
                    class: "p-1.5 rounded-full text-muted-foreground hover:text-foreground hover:bg-accent transition cursor-pointer",
                    onclick: close_modal,
                    XIcon { class: "w-5 h-5".to_string() }
                }
            }
            div { class: "p-4 space-y-4",
                if *success.read() {
                    div { class: "p-4 bg-emerald-500/10 border border-emerald-500/25 rounded-xl text-emerald-700 dark:text-emerald-300 text-center flex flex-col items-center gap-1.5",
                        CheckCircleIcon { class: "w-7 h-7".to_string() }
                        p { class: "font-medium", "GIF uploaded successfully!" }
                        p { class: "text-sm opacity-80",
                            "Your GIF is now available in the GIF picker."
                        }
                    }
                }
                if !*success.read() {
                    if selected_file.read().is_none() {
                        div { class: "flex items-center justify-center w-full",
                            // On the web the label stands for the page's file input;
                            // elsewhere the button opens the platform's picker.
                            if cfg!(feature = "web") {
                                label { class: "flex flex-col items-center justify-center w-full h-40 border-2 border-border border-dashed rounded-xl cursor-pointer hover:bg-muted/50 transition",
                                    div { class: "flex flex-col items-center justify-center py-4 gap-2",
                                        div { class: "w-12 h-12 rounded-full nb-orb-surface flex items-center justify-center",
                                            FilmIcon { class: "w-6 h-6 text-muted-foreground".to_string() }
                                        }
                                        p { class: "text-sm text-muted-foreground",
                                            span { class: "font-semibold text-foreground", "Click to upload" }
                                            " or drag and drop"
                                        }
                                        p { class: "text-xs text-muted-foreground",
                                            "GIF files only (max 21MB)"
                                        }
                                    }
                                    input {
                                        id: "{picker.input_id()}",
                                        class: "hidden",
                                        r#type: "file",
                                        accept: "{GIF_SPEC.accept}",
                                        onchange: move |_| picker.take_input(GIF_SPEC, picked),
                                    }
                                }
                            } else {
                                button {
                                    r#type: "button",
                                    class: "flex flex-col items-center justify-center w-full h-40 border-2 border-border border-dashed rounded-xl hover:bg-muted/50 transition cursor-pointer",
                                    onclick: move |_| picker.pick(GIF_SPEC, picked),
                                    div { class: "flex flex-col items-center justify-center py-4 gap-2",
                                        div { class: "w-12 h-12 rounded-full nb-orb-surface flex items-center justify-center",
                                            FilmIcon { class: "w-6 h-6 text-muted-foreground".to_string() }
                                        }
                                        p { class: "text-sm text-muted-foreground",
                                            span { class: "font-semibold text-foreground", "Click to upload" }
                                            " a GIF from your device"
                                        }
                                        p { class: "text-xs text-muted-foreground",
                                            "GIF files only (max 21MB)"
                                        }
                                    }
                                }
                            }
                        }
                    } else {
                        if let Some((file, preview_url)) = selected_file.read().as_ref() {
                            div { class: "p-4 bg-muted/50 border border-border rounded-xl space-y-3",
                                div { class: "flex items-start gap-4",
                                    div { class: "w-24 h-24 rounded-lg overflow-hidden bg-muted shrink-0",
                                        if let Some(url) = preview_url {
                                            img {
                                                class: "w-full h-full object-cover",
                                                src: "{url}",
                                                alt: "Preview",
                                            }
                                        } else {
                                            img {
                                                class: "w-full h-full object-cover",
                                                src: format!(
                                                    "data:image/gif;base64,{}",
                                                    base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &file.bytes),
                                                ),
                                                alt: "Preview",
                                            }
                                        }
                                    }
                                    div { class: "flex-1 min-w-0",
                                        p { class: "text-sm font-medium text-foreground truncate",
                                            "{file.name}"
                                        }
                                        p { class: "text-xs text-muted-foreground",
                                            "{format_bytes(file.bytes.len())}"
                                        }
                                        button {
                                            r#type: "button",
                                            class: "mt-2 px-3 py-1 text-xs text-destructive hover:bg-destructive/10 rounded-lg transition cursor-pointer",
                                            onclick: handle_clear,
                                            "Remove"
                                        }
                                    }
                                }
                            }
                        }
                    }
                    div {
                        label { class: "block text-sm font-medium text-foreground mb-2",
                            "Caption / Search Terms"
                        }
                        input {
                            class: "w-full px-4 py-2.5 border border-border rounded-lg bg-background text-foreground placeholder:text-muted-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500 focus:border-transparent",
                            r#type: "text",
                            placeholder: "e.g., funny cat, reaction, celebration...",
                            value: "{caption}",
                            disabled: *uploading.read(),
                            oninput: move |evt| caption.set(evt.value().clone()),
                        }
                        p { class: "mt-1 text-xs text-muted-foreground",
                            "This will be used for search and accessibility"
                        }
                    }
                    div {
                        label { class: "block text-sm font-medium text-foreground mb-2",
                            "Upload to"
                        }
                        select {
                            class: "w-full px-4 py-2.5 border border-border rounded-lg bg-background text-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500",
                            disabled: *uploading.read(),
                            onchange: move |evt| {
                                match evt.value().as_str() {
                                    #[cfg(feature = "web")]
                                    "nostr.build" => upload_server.set(UploadServer::NostrBuild),
                                    "blossom" => upload_server.set(UploadServer::Blossom),
                                    _ => {}
                                }
                            },
                            if cfg!(feature = "web") {
                                option {
                                    value: "nostr.build",
                                    selected: *upload_server.read() == UploadServer::NostrBuild,
                                    "nostr.build (Recommended)"
                                }
                            }
                            option {
                                value: "blossom",
                                selected: *upload_server.read() == UploadServer::Blossom,
                                "Blossom"
                            }
                        }
                    }
                    if *upload_server.read() == UploadServer::Blossom {
                        BlossomServerSelect {
                            selected: selected_blossom_server,
                            disabled: *uploading.read(),
                            class: Some("w-full px-4 py-2.5 border border-border rounded-lg bg-background text-foreground focus:outline-hidden focus:ring-2 focus:ring-blue-500".to_string()),
                        }
                    }
                    if *uploading.read() {
                        div { class: "space-y-2",
                            div { class: "w-full bg-muted rounded-full h-2 overflow-hidden",
                                div {
                                    class: "bg-blue-500 h-2 rounded-full transition-all duration-300",
                                    style: format!("width: {}%", progress.read().unwrap_or(0.0)),
                                }
                            }
                            p { class: "text-xs text-muted-foreground text-center tabular-nums",
                                {
                                    if let Some(p) = *progress.read() {
                                        format!("Uploading... {:.0}%", p)
                                    } else {
                                        "Uploading...".to_string()
                                    }
                                }
                            }
                        }
                    }
                    if let Some(err) = error.read().as_ref() {
                        div { class: "p-3 bg-destructive/10 border border-destructive/25 rounded-xl text-destructive text-sm",
                            "{err}"
                        }
                    }
                }
            }
            if !*success.read() {
                div { class: "flex justify-end gap-3 p-4 border-t border-border",
                    button {
                        r#type: "button",
                        class: "px-4 py-2 text-foreground hover:bg-accent rounded-full transition cursor-pointer disabled:opacity-50",
                        disabled: *uploading.read(),
                        onclick: close_modal,
                        "Cancel"
                    }
                    button {
                        r#type: "button",
                        class: "px-5 py-2 bg-emerald-600 hover:bg-emerald-700 text-white rounded-full font-semibold transition disabled:opacity-50 disabled:cursor-not-allowed inline-flex items-center gap-2 cursor-pointer",
                        disabled: *uploading.read() || selected_file.read().is_none()
                            || caption.read().trim().is_empty(),
                        onclick: handle_upload,
                        if *uploading.read() {
                            span { class: "inline-block w-4 h-4 border-2 border-white border-t-transparent rounded-full animate-spin" }
                            "Uploading..."
                        } else {
                            UploadIcon { class: "w-4 h-4".to_string() }
                            "Upload GIF"
                        }
                    }
                }
            }
        }
    }
}
/// Release the preview object URL of the selected file, if it has one —
/// when it is replaced, cleared, uploaded or the modal closes. Off the web
/// there is never one.
fn release_preview_url(selected: &Option<(PickedFile, Option<String>)>) {
    if let Some((_, preview_url)) = selected {
        crate::platform::download::revoke_object_url(preview_url.as_deref());
    }
}
