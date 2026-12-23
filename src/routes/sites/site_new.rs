//! `/sites/new` — Publish a NIP-5A Static Website or NIP-5D Interactive Napplet.
//!
//! Supports multi-file selection (`FilePicker::pick_multiple`), Dioxus 0.7 drag-and-drop
//! (`ondrop` + `HasFileData::files()`), raw original Blossom uploads (preserving exact
//! deterministic SHA-256 digests), aggregate `x` tagging, and NIP-5D `R`/`O` capabilities.

use dioxus::html::HasFileData;
use dioxus::prelude::*;
use nostr_sdk::prelude::{EventBuilder, Kind};
use nostrblue_protocol::nsite::{
    build_nsite_manifest_tags, content_type_for_site_path, normalize_and_validate_path,
    NappletCapability, KIND_NAPPLET_NAMED, KIND_NAPPLET_ROOT, KIND_NSITE_NAMED, KIND_NSITE_ROOT,
};

use crate::components::icons::{
    ArrowLeftIcon, CheckCircleIcon, FileTextIcon, FolderIcon, GlobeIcon, ShieldIcon, SparklesIcon,
    SpinnerIcon, TrashIcon, UploadIcon,
};
use crate::hooks::use_file_picker::{use_file_picker, FilePicked, FileSpec};
use crate::routes::Route;
use crate::stores::auth_store;
use crate::stores::media::blossom_store::{
    self, upload_file_with_options, BlossomOptimizationMode,
};
use crate::stores::nsite::{fetch_manifest, register_active_site_manifest};
use crate::stores::publish_queue::enqueue_builder;
use crate::stores::publish_queue::types::QueueEventType;
use dioxus_primitives::toast::{consume_toast, ToastOptions};

const SITE_FILE_SPEC: FileSpec = FileSpec {
    accept: "*/*",
    max_bytes: 32 * 1024 * 1024,
};

#[derive(Clone, Debug, PartialEq)]
struct StagedSiteFile {
    id: u64,
    site_path: String,
    mime_type: String,
    bytes: Vec<u8>,
}

const STARTER_NAPPLET_HTML: &str = r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <title>Hello Nostr Site</title>
  <style>
    body { font-family: system-ui, sans-serif; margin: 2rem auto; max-width: 600px; padding: 0 1rem; color: #0f172a; background: #f8fafc; }
    button { background: #2563eb; color: #fff; border: 0; border-radius: 10px; padding: 10px 16px; font-weight: 600; cursor: pointer; }
    pre { background: #e2e8f0; padding: 12px; border-radius: 10px; overflow-x: auto; font-size: 12px; }
  </style>
</head>
<body>
  <h1>Hello from nostr.blue Sites!</h1>
  <p>This static bundle is SHA-256 verified from Blossom and signed on Nostr.</p>
  <button id="whoami">Check Signed-in Pubkey</button>
  <pre id="out">Click the button to test the sandboxed window.nostr bridge.</pre>
  <script>
    document.getElementById('whoami').addEventListener('click', async () => {
      const out = document.getElementById('out');
      try {
        const pk = await window.nostr.getPublicKey();
        out.textContent = 'Connected pubkey: ' + pk;
      } catch (e) {
        out.textContent = 'Bridge response: ' + (e && e.message ? e.message : e);
      }
    });
  </script>
</body>
</html>
"#;

#[component]
pub fn SiteNew() -> Element {
    let navigator = navigator();
    let auth = auth_store::AUTH_STATE.read();
    let is_authenticated = auth.is_authenticated;

    let mut is_napplet = use_signal(|| false);
    let mut is_named = use_signal(|| true);
    let mut d_tag = use_signal(String::new);
    let mut title = use_signal(String::new);
    let mut description = use_signal(String::new);
    let mut source_url = use_signal(String::new);
    let mut topics_input = use_signal(String::new);
    let mut req_pubkey = use_signal(|| true);
    let mut req_sign_score = use_signal(|| false);
    let mut opt_sign_any = use_signal(|| false);
    let mut opt_pay = use_signal(|| false);

    let mut staged_files = use_signal(Vec::<StagedSiteFile>::new);
    let next_file_id = use_signal(|| 1u64);
    let mut drag_over = use_signal(|| false);
    let mut publishing = use_signal(|| false);
    let mut status_msg = use_signal(|| None::<String>);
    let mut error_msg = use_signal(|| None::<String>);

    let picker = use_file_picker();
    let toast = consume_toast();

    let push_file = move |raw_name: String, bytes: Vec<u8>| {
        let mut next_file_id = next_file_id;
        let mut staged_files = staged_files;
        let normalized = normalize_and_validate_path(&raw_name)
            .unwrap_or_else(|_| format!("/{}", raw_name.trim_start_matches('/')));
        let mime = content_type_for_site_path(&normalized).to_string();
        let id = *next_file_id.peek();
        next_file_id.set(id + 1);
        let mut files = staged_files.write();
        if let Some(existing) = files.iter_mut().find(|f| f.site_path == normalized) {
            existing.bytes = bytes;
            existing.mime_type = mime;
        } else {
            files.push(StagedSiteFile {
                id,
                site_path: normalized,
                mime_type: mime,
                bytes,
            });
        }
    };

    let enqueue_picked = move |results: Vec<FilePicked>| {
        let mut error_msg = error_msg;
        let mut errs = Vec::new();
        for res in results {
            match res {
                Ok(pf) => push_file(pf.name, pf.bytes),
                Err(e) => errs.push(e),
            }
        }
        if !errs.is_empty() {
            error_msg.set(Some(errs.join("; ")));
        }
    };

    let selected_kind: u16 = match (*is_napplet.read(), *is_named.read()) {
        (false, true) => KIND_NSITE_NAMED,
        (false, false) => KIND_NSITE_ROOT,
        (true, true) => KIND_NAPPLET_NAMED,
        (true, false) => KIND_NAPPLET_ROOT,
    };

    let has_index = staged_files
        .read()
        .iter()
        .any(|f| f.site_path.eq_ignore_ascii_case("/index.html"));

    let can_publish = is_authenticated
        && !*publishing.read()
        && !staged_files.read().is_empty()
        && (!*is_named.read() || !d_tag.read().trim().is_empty());

    let handle_publish = move |_| {
        if !can_publish {
            return;
        }
        let files_snap = staged_files.read().clone();
        let kind = selected_kind;
        let d_val = d_tag.read().trim().to_string();
        let title_val = title.read().trim().to_string();
        let desc_val = description.read().trim().to_string();
        let src_val = source_url.read().trim().to_string();
        let topic_tags: Vec<String> = topics_input
            .read()
            .split(',')
            .map(|s| s.trim().trim_start_matches('#').to_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        let nap = *is_napplet.read();
        let cap_pk = *req_pubkey.read();
        let cap_score = *req_sign_score.read();
        let cap_sign = *opt_sign_any.read();
        let cap_pay = *opt_pay.read();

        spawn(async move {
            publishing.set(true);
            error_msg.set(None);
            let total = files_snap.len();
            let mut uploaded_paths: Vec<(String, String)> = Vec::with_capacity(total);

            for (idx, file) in files_snap.into_iter().enumerate() {
                status_msg.set(Some(format!(
                    "Uploading {}/{}: {}…",
                    idx + 1,
                    total,
                    file.site_path
                )));
                match upload_file_with_options(
                    file.bytes,
                    file.mime_type,
                    100,
                    None,
                    BlossomOptimizationMode::RawOriginal,
                )
                .await
                {
                    Ok(meta) => {
                        uploaded_paths.push((file.site_path, meta.sha256));
                    }
                    Err(e) => {
                        error_msg.set(Some(format!("Upload failed for {}: {e}", file.site_path)));
                        status_msg.set(None);
                        publishing.set(false);
                        return;
                    }
                }
            }

            let mut required_caps = Vec::new();
            let mut optional_caps = Vec::new();
            if nap {
                if cap_pk {
                    required_caps.push(NappletCapability::GetPublicKey);
                }
                if cap_score {
                    required_caps.push(NappletCapability::SignEvent { kind: Some(30762) });
                }
                if cap_sign {
                    optional_caps.push(NappletCapability::SignEvent { kind: None });
                }
                if cap_pay {
                    optional_caps.push(NappletCapability::ValuePayment);
                }
            }

            let servers = blossom_store::get_servers();
            let tags = build_nsite_manifest_tags(
                kind,
                if d_val.is_empty() { None } else { Some(d_val.as_str()) },
                &uploaded_paths,
                &servers,
                if title_val.is_empty() { None } else { Some(title_val.as_str()) },
                if desc_val.is_empty() { None } else { Some(desc_val.as_str()) },
                if src_val.is_empty() { None } else { Some(src_val.as_str()) },
                &[],
                &required_caps,
                &optional_caps,
                &topic_tags,
            );

            status_msg.set(Some("Signing & publishing manifest event…".to_string()));
            let builder = EventBuilder::new(Kind::from(kind), "").tags(tags);
            match enqueue_builder(builder, QueueEventType::Nsite).await {
                Ok(ev) => {
                    toast.success(
                        "Published site manifest to relays!".to_string(),
                        ToastOptions::new(),
                    );
                    if let Some(manifest) = nostrblue_protocol::nsite::parse_manifest_event(&ev) {
                        let addr = manifest.target().to_route_address();
                        register_active_site_manifest(manifest.clone());
                        let _ = fetch_manifest(&manifest.target()).await;
                        navigator.push(Route::SiteBrowser { address: addr });
                    } else {
                        navigator.push(Route::SitesHome {});
                    }
                }
                Err(e) => {
                    error_msg.set(Some(format!("Failed to publish manifest: {e}")));
                }
            }
            status_msg.set(None);
            publishing.set(false);
        });
    };

    rsx! {
        div { class: "min-h-screen bg-background pb-16",
            header { class: "sticky top-0 z-30 bg-background/90 backdrop-blur-md border-b border-border pt-safe-top",
                div { class: "h-[52px] px-3 sm:px-5 flex items-center justify-between gap-2 max-w-4xl mx-auto",
                    div { class: "flex items-center gap-2 min-w-0",
                        Link {
                            to: Route::SitesHome {},
                            aria_label: "Back to Sites",
                            class: "p-2 rounded-xl text-muted-foreground hover:text-foreground hover:bg-accent transition",
                            ArrowLeftIcon { class: "w-4 h-4".to_string() }
                        }
                        h1 { class: "text-sm sm:text-base font-bold text-foreground truncate",
                            "Publish Site or Napplet"
                        }
                    }
                    span { class: "text-xs font-mono px-2 py-0.5 rounded-full bg-muted text-muted-foreground",
                        "kind {selected_kind}"
                    }
                }
            }

            div { class: "max-w-4xl mx-auto px-3 sm:px-5 py-6 space-y-5",
                if !is_authenticated {
                    div { class: "rounded-2xl border border-border bg-card p-6 text-center space-y-2",
                        p { class: "text-sm font-semibold text-foreground", "Sign in required" }
                        p { class: "text-xs text-muted-foreground",
                            "Sign in with your Nostr account to upload blobs to Blossom and publish NIP-5A/5D manifests."
                        }
                    }
                } else {
                    // 1. Format & Addressing mode
                    div { class: "rounded-2xl border border-border bg-card p-5 space-y-4",
                        div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                            button {
                                r#type: "button",
                                class: if !*is_napplet.read() {
                                    "p-3.5 rounded-xl border-2 border-primary bg-primary/[0.06] text-left transition cursor-pointer"
                                } else {
                                    "p-3.5 rounded-xl border border-border bg-background hover:border-primary/40 text-left transition cursor-pointer"
                                },
                                onclick: move |_| is_napplet.set(false),
                                div { class: "flex items-center gap-2 text-sm font-semibold text-foreground",
                                    GlobeIcon { class: "w-4 h-4 text-cyan-500".to_string() }
                                    "NIP-5A Static Site"
                                }
                                p { class: "text-xs text-muted-foreground mt-1",
                                    "Blogs, docs, portfolios, or single-page web apps (kind 35128 / 15128)."
                                }
                            }
                            button {
                                r#type: "button",
                                class: if *is_napplet.read() {
                                    "p-3.5 rounded-xl border-2 border-primary bg-primary/[0.06] text-left transition cursor-pointer"
                                } else {
                                    "p-3.5 rounded-xl border border-border bg-background hover:border-primary/40 text-left transition cursor-pointer"
                                },
                                onclick: move |_| is_napplet.set(true),
                                div { class: "flex items-center gap-2 text-sm font-semibold text-foreground",
                                    SparklesIcon { class: "w-4 h-4 text-violet-500".to_string() }
                                    "NIP-5D Interactive Napplet"
                                }
                                p { class: "text-xs text-muted-foreground mt-1",
                                    "Interactive Nostr apps & games declaring signer/payment capabilities (kind 35129 / 15129)."
                                }
                            }
                        }

                        div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                            div { class: "space-y-1.5",
                                label { class: "text-xs font-semibold text-foreground", "Title" }
                                input {
                                    r#type: "text",
                                    value: "{title}",
                                    placeholder: "My Decentralized App",
                                    class: "w-full px-3 py-2 rounded-xl bg-background border border-border text-sm text-foreground",
                                    oninput: move |e| title.set(e.value()),
                                }
                            }
                            div { class: "space-y-1.5",
                                div { class: "flex items-center justify-between",
                                    label { class: "text-xs font-semibold text-foreground",
                                        if *is_named.read() { "Identifier (d-tag) *" } else { "Root Site (replaces pubkey root)" }
                                    }
                                    button {
                                        r#type: "button",
                                        class: "text-[11px] font-medium text-primary hover:underline cursor-pointer",
                                        onclick: move |_| {
                                            let next = !*is_named.peek();
                                            is_named.set(next);
                                        },
                                        if *is_named.read() { "Switch to Root Site" } else { "Switch to Named Site" }
                                    }
                                }
                                if *is_named.read() {
                                    input {
                                        r#type: "text",
                                        value: "{d_tag}",
                                        placeholder: "my-arcade-game",
                                        class: "w-full px-3 py-2 rounded-xl bg-background border border-border text-sm font-mono text-foreground",
                                        oninput: move |e| d_tag.set(e.value()),
                                    }
                                } else {
                                    div { class: "px-3 py-2 rounded-xl bg-muted/50 border border-border text-xs text-muted-foreground",
                                        "Publishes to your pubkey's replaceable root site (no d-tag)."
                                    }
                                }
                            }
                        }

                        div { class: "space-y-1.5",
                            label { class: "text-xs font-semibold text-foreground", "Description" }
                            textarea {
                                rows: "2",
                                value: "{description}",
                                placeholder: "Short summary shown on /sites, profile tabs, and feed cards…",
                                class: "w-full px-3 py-2 rounded-xl bg-background border border-border text-sm text-foreground",
                                oninput: move |e| description.set(e.value()),
                            }
                        }

                        div { class: "grid grid-cols-1 sm:grid-cols-2 gap-3",
                            div { class: "space-y-1.5",
                                label { class: "text-xs font-semibold text-foreground", "Tags (comma-separated)" }
                                input {
                                    r#type: "text",
                                    value: "{topics_input}",
                                    placeholder: "game, puzzle, tool",
                                    class: "w-full px-3 py-2 rounded-xl bg-background border border-border text-xs text-foreground",
                                    oninput: move |e| topics_input.set(e.value()),
                                }
                            }
                            div { class: "space-y-1.5",
                                label { class: "text-xs font-semibold text-foreground", "Source URL (optional)" }
                                input {
                                    r#type: "url",
                                    value: "{source_url}",
                                    placeholder: "https://… or naddr1…",
                                    class: "w-full px-3 py-2 rounded-xl bg-background border border-border text-xs font-mono text-foreground",
                                    oninput: move |e| source_url.set(e.value()),
                                }
                            }
                        }

                        if *is_napplet.read() {
                            div { class: "pt-3 border-t border-border/70 space-y-2",
                                div { class: "flex items-center gap-1.5 text-xs font-semibold text-foreground",
                                    ShieldIcon { class: "w-3.5 h-3.5 text-primary".to_string() }
                                    "Declared NIP-5D Capabilities"
                                }
                                div { class: "grid grid-cols-1 sm:grid-cols-2 gap-2 text-xs",
                                    label { class: "flex items-center gap-2 p-2.5 rounded-xl bg-muted/40 border border-border cursor-pointer",
                                        input {
                                            r#type: "checkbox",
                                            checked: *req_pubkey.read(),
                                            onchange: move |e| req_pubkey.set(e.checked()),
                                        }
                                        span { "Required: Read Public Key (getPublicKey)" }
                                    }
                                    label { class: "flex items-center gap-2 p-2.5 rounded-xl bg-muted/40 border border-border cursor-pointer",
                                        input {
                                            r#type: "checkbox",
                                            checked: *req_sign_score.read(),
                                            onchange: move |e| req_sign_score.set(e.checked()),
                                        }
                                        span { "Required: Sign Game Scores (kind 30762)" }
                                    }
                                    label { class: "flex items-center gap-2 p-2.5 rounded-xl bg-muted/40 border border-border cursor-pointer",
                                        input {
                                            r#type: "checkbox",
                                            checked: *opt_sign_any.read(),
                                            onchange: move |e| opt_sign_any.set(e.checked()),
                                        }
                                        span { "Optional: Sign Nostr Events (signEvent)" }
                                    }
                                    label { class: "flex items-center gap-2 p-2.5 rounded-xl bg-muted/40 border border-border cursor-pointer",
                                        input {
                                            r#type: "checkbox",
                                            checked: *opt_pay.read(),
                                            onchange: move |e| opt_pay.set(e.checked()),
                                        }
                                        span { "Optional: Request Lightning Payments (value)" }
                                    }
                                }
                            }
                        }
                    }

                    // 2. Site files dropzone & staging table
                    div {
                        class: if *drag_over.read() {
                            "rounded-2xl border-2 border-dashed border-primary bg-primary/[0.06] p-5 space-y-4 transition"
                        } else {
                            "rounded-2xl border border-border bg-card p-5 space-y-4 transition"
                        },
                        ondragover: move |e| {
                            e.prevent_default();
                            drag_over.set(true);
                        },
                        ondragleave: move |_| drag_over.set(false),
                        ondrop: move |evt| {
                            evt.prevent_default();
                            drag_over.set(false);
                            let dropped = evt.files();
                            if dropped.is_empty() {
                                return;
                            }
                            spawn(async move {
                                for f in dropped {
                                    let name = f.name();
                                    if let Ok(bytes) = f.read_bytes().await {
                                        push_file(name, bytes.to_vec());
                                    }
                                }
                            });
                        },
                        div { class: "flex items-center justify-between gap-2 flex-wrap",
                            div { class: "flex items-center gap-2",
                                FolderIcon { class: "w-4 h-4 text-primary".to_string() }
                                h2 { class: "text-sm font-semibold text-foreground",
                                    "Site Bundle Files ({staged_files.read().len()})"
                                }
                            }
                            div { class: "flex items-center gap-2",
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl border border-border bg-background hover:bg-accent text-xs font-medium text-foreground cursor-pointer",
                                    onclick: move |_| {
                                        push_file(
                                            "/index.html".to_string(),
                                            STARTER_NAPPLET_HTML.as_bytes().to_vec(),
                                        );
                                    },
                                    FileTextIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Insert Starter index.html"
                                }
                                input {
                                    id: "{picker.input_id()}",
                                    r#type: "file",
                                    multiple: true,
                                    class: "hidden",
                                    onchange: move |_| {
                                        picker.take_input_multiple(SITE_FILE_SPEC, enqueue_picked);
                                    },
                                }
                                button {
                                    r#type: "button",
                                    class: "inline-flex items-center gap-1.5 px-3 py-1.5 rounded-xl bg-primary/12 text-primary hover:bg-primary/20 text-xs font-semibold cursor-pointer",
                                    onclick: move |_| {
                                        picker.pick_multiple(SITE_FILE_SPEC, enqueue_picked);
                                    },
                                    UploadIcon { class: "w-3.5 h-3.5".to_string() }
                                    "Add Files"
                                }
                            }
                        }

                        if staged_files.read().is_empty() {
                            div { class: "py-10 text-center border border-dashed border-border rounded-xl text-xs text-muted-foreground space-y-1",
                                p { class: "font-medium text-foreground",
                                    "Drop HTML, JS, CSS, SVG, WASM, or image files here"
                                }
                                p { "Include /index.html as your site's entry point. Files are uploaded raw to your Blossom servers." }
                            }
                        } else {
                            if !has_index {
                                div { class: "p-2.5 rounded-xl bg-amber-500/12 border border-amber-500/30 text-xs text-amber-700 dark:text-amber-300",
                                    "Tip: Add or rename one file to /index.html so browsers can load the root page."
                                }
                            }
                            div { class: "divide-y divide-border border border-border rounded-xl overflow-hidden",
                                for file in staged_files.read().clone() {
                                    {
                                        let fid = file.id;
                                        let kb = (file.bytes.len() as f64 / 1024.0).max(0.1);
                                        rsx! {
                                            div {
                                                key: "sf-{fid}",
                                                class: "p-2.5 bg-background flex items-center gap-2.5",
                                                input {
                                                    r#type: "text",
                                                    value: "{file.site_path}",
                                                    aria_label: "Site file path",
                                                    class: "flex-1 min-w-0 px-2.5 py-1 rounded-lg bg-muted/40 border border-border text-xs font-mono text-foreground",
                                                    oninput: move |e| {
                                                        let val = e.value();
                                                        let mut list = staged_files.write();
                                                        if let Some(slot) = list.iter_mut().find(|x| x.id == fid) {
                                                            slot.site_path = val;
                                                        }
                                                    },
                                                }
                                                span { class: "text-[11px] text-muted-foreground font-mono shrink-0",
                                                    "{kb:.1} KB"
                                                }
                                                button {
                                                    r#type: "button",
                                                    aria_label: "Remove file",
                                                    class: "p-1.5 rounded-lg text-muted-foreground hover:text-destructive hover:bg-destructive/10 cursor-pointer",
                                                    onclick: move |_| {
                                                        staged_files.write().retain(|x| x.id != fid);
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

                    if let Some(ref err) = *error_msg.read() {
                        div { class: "p-3.5 rounded-xl border border-destructive/40 bg-destructive/10 text-xs text-destructive",
                            "{err}"
                        }
                    }

                    if let Some(ref st) = *status_msg.read() {
                        div { class: "p-3.5 rounded-xl border border-primary/30 bg-primary/10 text-xs text-primary flex items-center gap-2",
                            SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                            span { "{st}" }
                        }
                    }

                    div { class: "flex items-center justify-end gap-3",
                        Link {
                            to: Route::SitesHome {},
                            class: "px-4 py-2 rounded-xl border border-border bg-card hover:bg-accent text-xs font-semibold text-foreground",
                            "Cancel"
                        }
                        button {
                            r#type: "button",
                            disabled: !can_publish,
                            class: "inline-flex items-center gap-2 px-5 py-2.5 rounded-xl bg-primary hover:bg-primary/90 text-primary-foreground text-xs font-semibold transition disabled:opacity-40 cursor-pointer",
                            onclick: handle_publish,
                            if *publishing.read() {
                                SpinnerIcon { class: "w-4 h-4 animate-spin".to_string() }
                                span { "Publishing…" }
                            } else {
                                CheckCircleIcon { class: "w-4 h-4".to_string() }
                                span { "Upload to Blossom & Publish" }
                            }
                        }
                    }
                }
            }
        }
    }
}
