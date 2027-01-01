//! `/sites/new` — Publish a NIP-5A Static Website or NIP-5D Interactive Napplet.
//!
//! Supports multi-file selection (`FilePicker::pick_multiple`), Dioxus 0.7 drag-and-drop
//! (`ondrop` + `HasFileData::files()`), raw original Blossom uploads (preserving exact
//! deterministic SHA-256 digests), aggregate `x` tagging, and NIP-5D `R`/`O` capabilities.

use std::collections::{HashMap, HashSet};

use dioxus::html::HasFileData;
use dioxus::prelude::*;
use nostr_sdk::prelude::{EventBuilder, Kind};
use nostrblue_protocol::nsite::{
    build_nsite_manifest_tags, content_type_for_site_path, is_named_kind, is_valid_dns_label,
    is_valid_nsite_d_tag, normalize_and_validate_path, NappletCapability, KIND_NAPPLET_NAMED,
    KIND_NAPPLET_ROOT, KIND_NSITE_NAMED, KIND_NSITE_ROOT, MAX_DNS_LABEL_LEN, MAX_NSITE_DTAG_LEN,
};

use crate::components::icons::{
    CheckCircleIcon, FileTextIcon, FolderIcon, GlobeIcon, ShieldIcon, SparklesIcon, SpinnerIcon,
    TrashIcon, UploadIcon,
};
use crate::components::{ComposerShell, ComposerWidth};
use crate::hooks::use_file_picker::{use_file_picker, FilePicked, FileSpec};
use crate::routes::Route;
use crate::stores::auth_store;
use crate::stores::create_menu_store::CreateAction;
use crate::stores::media::blossom_store::{
    self, upload_file_with_options, BlossomOptimizationMode,
};
use crate::stores::nsite::{fetch_manifest, register_active_site_manifest};
use crate::stores::publish_queue::enqueue_builder;
use crate::stores::publish_queue::types::QueueEventType;
use nostrblue_ui::toast::{consume_toast, ToastOptions};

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

#[derive(Clone, Debug, PartialEq)]
struct PreparedSiteFile {
    site_path: String,
    mime_type: String,
    bytes: Vec<u8>,
}

/// Validate `d_tag` against the selected NIP-5A / NIP-5D manifest kind.
fn validate_site_d_tag(kind: u16, raw: &str) -> Result<Option<String>, String> {
    if !is_named_kind(kind) {
        return Ok(None);
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Identifier (d-tag) is required for named sites.".to_string());
    }
    if kind == KIND_NSITE_NAMED {
        if !is_valid_nsite_d_tag(trimmed) {
            return Err(format!(
                "NIP-5A site identifier must be 1–{MAX_NSITE_DTAG_LEN} lowercase letters, digits, or hyphens (no leading or trailing hyphen)."
            ));
        }
    } else if !is_valid_dns_label(trimmed, MAX_DNS_LABEL_LEN) {
        return Err(format!(
            "Napplet identifier must be 1–{MAX_DNS_LABEL_LEN} lowercase letters, digits, or hyphens (no leading or trailing hyphen)."
        ));
    }
    Ok(Some(trimmed.to_string()))
}

/// Validate and normalize one staged site file path (must be a safe relative path
/// that resolves to a concrete file rather than bare `"/"`).
fn validate_site_file_path(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("File path cannot be empty.".to_string());
    }
    let norm = normalize_and_validate_path(trimmed)?;
    if norm == "/" {
        return Err("File path must include a filename (e.g. /index.html).".to_string());
    }
    Ok(norm)
}

/// Update a staged file's editable path and immediately recompute its MIME type.
fn update_staged_file_path(slot: &mut StagedSiteFile, new_path: String) {
    let mime_source = normalize_and_validate_path(&new_path)
        .unwrap_or_else(|_| new_path.trim().to_string());
    slot.mime_type = content_type_for_site_path(&mime_source).to_string();
    slot.site_path = new_path;
}

/// Compute per-row validation errors (invalid path or duplicate normalized path)
/// for live UI feedback.
fn validate_staged_file_errors(files: &[StagedSiteFile]) -> HashMap<u64, String> {
    let mut errors = HashMap::new();
    let mut seen: HashMap<String, u64> = HashMap::new();
    for file in files {
        match validate_site_file_path(&file.site_path) {
            Ok(norm) => {
                if let Some(&first_id) = seen.get(&norm) {
                    let msg = format!("Duplicate file path: {norm}");
                    errors.entry(first_id).or_insert_with(|| msg.clone());
                    errors.insert(file.id, msg);
                } else {
                    seen.insert(norm, file.id);
                }
            }
            Err(e) => {
                errors.insert(file.id, e);
            }
        }
    }
    errors
}

/// Validate all staged files and recompute normalized paths and MIME types before
/// uploading anything to Blossom.
fn prepare_staged_files_for_upload(
    files: &[StagedSiteFile],
) -> Result<Vec<PreparedSiteFile>, String> {
    if files.is_empty() {
        return Err("Add at least one file before publishing.".to_string());
    }
    let mut seen = HashSet::with_capacity(files.len());
    let mut prepared = Vec::with_capacity(files.len());
    for file in files {
        let norm_path = validate_site_file_path(&file.site_path)
            .map_err(|e| format!("Invalid path '{}': {e}", file.site_path))?;
        if !seen.insert(norm_path.clone()) {
            return Err(format!("Duplicate file path: {norm_path}"));
        }
        let mime_type = content_type_for_site_path(&norm_path).to_string();
        prepared.push(PreparedSiteFile {
            site_path: norm_path,
            mime_type,
            bytes: file.bytes.clone(),
        });
    }
    Ok(prepared)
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

    let push_file = move |raw_name: String, bytes: Vec<u8>| -> Result<(), String> {
        let mut next_file_id = next_file_id;
        let mut staged_files = staged_files;
        let normalized = validate_site_file_path(&raw_name)?;
        let mime = content_type_for_site_path(&normalized).to_string();
        let id = *next_file_id.peek();
        next_file_id.set(id + 1);
        let mut files = staged_files.write();
        if let Some(existing) = files.iter_mut().find(|f| {
            normalize_and_validate_path(&f.site_path).ok().as_deref() == Some(normalized.as_str())
                || f.site_path == normalized
        }) {
            existing.site_path = normalized;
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
        Ok(())
    };

    let enqueue_picked = move |results: Vec<FilePicked>| {
        let mut error_msg = error_msg;
        let mut errs = Vec::new();
        for res in results {
            match res {
                Ok(pf) => {
                    if let Err(e) = push_file(pf.name.clone(), pf.bytes) {
                        errs.push(format!("{}: {e}", pf.name));
                    }
                }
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

    let d_tag_val = d_tag.read().clone();
    let d_tag_validation = validate_site_d_tag(selected_kind, &d_tag_val);
    let d_tag_inline_error = if *is_named.read() && !d_tag_val.trim().is_empty() {
        d_tag_validation.as_ref().err().cloned()
    } else {
        None
    };

    let staged_snapshot = staged_files.read().clone();
    let staged_file_errors = validate_staged_file_errors(&staged_snapshot);
    let has_index = staged_snapshot.iter().any(|f| {
        normalize_and_validate_path(&f.site_path)
            .is_ok_and(|p| p.eq_ignore_ascii_case("/index.html"))
    });

    let can_publish = is_authenticated
        && !*publishing.read()
        && !staged_snapshot.is_empty()
        && d_tag_validation.is_ok()
        && staged_file_errors.is_empty();

    let handle_publish = move |_| {
        if *publishing.peek() || !auth_store::AUTH_STATE.peek().is_authenticated {
            return;
        }
        let kind = match (*is_napplet.peek(), *is_named.peek()) {
            (false, true) => KIND_NSITE_NAMED,
            (false, false) => KIND_NSITE_ROOT,
            (true, true) => KIND_NAPPLET_NAMED,
            (true, false) => KIND_NAPPLET_ROOT,
        };
        let d_raw = d_tag.peek().clone();
        let validated_d_tag = match validate_site_d_tag(kind, &d_raw) {
            Ok(d) => d,
            Err(e) => {
                error_msg.set(Some(e));
                return;
            }
        };
        let files_snap = staged_files.peek().clone();
        let prepared_files = match prepare_staged_files_for_upload(&files_snap) {
            Ok(files) => files,
            Err(e) => {
                error_msg.set(Some(e));
                return;
            }
        };
        let title_val = title.peek().trim().to_string();
        let desc_val = description.peek().trim().to_string();
        let src_val = source_url.peek().trim().to_string();
        let topic_tags: Vec<String> = topics_input
            .peek()
            .split(',')
            .map(|s| s.trim().trim_start_matches('#').to_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        let nap = *is_napplet.peek();
        let cap_pk = *req_pubkey.peek();
        let cap_score = *req_sign_score.peek();
        let cap_sign = *opt_sign_any.peek();
        let cap_pay = *opt_pay.peek();

        spawn(async move {
            publishing.set(true);
            error_msg.set(None);
            let total = prepared_files.len();
            let mut uploaded_paths: Vec<(String, String)> = Vec::with_capacity(total);

            for (idx, file) in prepared_files.into_iter().enumerate() {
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
                validated_d_tag.as_deref(),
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
        ComposerShell {
            action: Some(CreateAction::Site),
            title: "Publish Site or Napplet".to_string(),
            subtitle: Some(format!("kind {selected_kind}")),
            width: ComposerWidth::Studio,
            back_route: Some(Route::SitesHome {}),
            error: error_msg.read().clone(),
            on_dismiss_error: move |_| error_msg.set(None),
            div { class: "space-y-5",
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
                                        placeholder: "arcade-game",
                                        aria_invalid: d_tag_inline_error.is_some(),
                                        class: if d_tag_inline_error.is_some() {
                                            "w-full px-3 py-2 rounded-xl bg-background border border-destructive text-sm font-mono text-foreground"
                                        } else {
                                            "w-full px-3 py-2 rounded-xl bg-background border border-border text-sm font-mono text-foreground"
                                        },
                                        oninput: move |e| d_tag.set(e.value()),
                                    }
                                    if let Some(ref d_err) = d_tag_inline_error {
                                        p { class: "text-[11px] text-destructive", "{d_err}" }
                                    } else {
                                        p { class: "text-[11px] text-muted-foreground",
                                            if selected_kind == KIND_NSITE_NAMED {
                                                "1–13 lowercase letters, digits, or hyphens (e.g. arcade-game)."
                                            } else {
                                                "1–63 lowercase letters, digits, or hyphens (RFC 1123 DNS label)."
                                            }
                                        }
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
                                let mut drop_errs = Vec::new();
                                for f in dropped {
                                    let name = f.name();
                                    if let Ok(bytes) = f.read_bytes().await
                                        && let Err(e) = push_file(name.clone(), bytes.to_vec())
                                    {
                                        drop_errs.push(format!("{name}: {e}"));
                                    }
                                }
                                if !drop_errs.is_empty() {
                                    error_msg.set(Some(drop_errs.join("; ")));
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
                                        let _ = push_file(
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
                                for file in staged_snapshot {
                                    {
                                        let fid = file.id;
                                        let kb = (file.bytes.len() as f64 / 1024.0).max(0.1);
                                        let path_err = staged_file_errors.get(&fid).cloned();
                                        rsx! {
                                            div {
                                                key: "sf-{fid}",
                                                class: "p-2.5 bg-background space-y-1",
                                                div { class: "flex items-center gap-2.5",
                                                    input {
                                                        r#type: "text",
                                                        value: "{file.site_path}",
                                                        aria_label: "Site file path",
                                                        aria_invalid: path_err.is_some(),
                                                        class: if path_err.is_some() {
                                                            "flex-1 min-w-0 px-2.5 py-1 rounded-lg bg-muted/40 border border-destructive text-xs font-mono text-foreground"
                                                        } else {
                                                            "flex-1 min-w-0 px-2.5 py-1 rounded-lg bg-muted/40 border border-border text-xs font-mono text-foreground"
                                                        },
                                                        oninput: move |e| {
                                                            let val = e.value();
                                                            let mut list = staged_files.write();
                                                            if let Some(slot) = list.iter_mut().find(|x| x.id == fid) {
                                                                update_staged_file_path(slot, val);
                                                            }
                                                        },
                                                    }
                                                    span { class: "hidden sm:inline text-[11px] text-muted-foreground font-mono shrink-0",
                                                        "{file.mime_type}"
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
                                                if let Some(ref err) = path_err {
                                                    p { class: "text-[11px] text-destructive", "{err}" }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_site_d_tag_enforces_nip5a_and_napplet_limits() {
        // KIND_NSITE_NAMED enforces <= 13 lowercase RFC 1123 chars.
        assert_eq!(
            validate_site_d_tag(KIND_NSITE_NAMED, "arcade-game").unwrap(),
            Some("arcade-game".to_string())
        );
        assert_eq!(
            validate_site_d_tag(KIND_NSITE_NAMED, "  a234567890123  ").unwrap(),
            Some("a234567890123".to_string())
        );
        assert!(validate_site_d_tag(KIND_NSITE_NAMED, "my-arcade-game").is_err());
        assert!(validate_site_d_tag(KIND_NSITE_NAMED, "").is_err());
        assert!(validate_site_d_tag(KIND_NSITE_NAMED, "UPPER").is_err());
        assert!(validate_site_d_tag(KIND_NSITE_NAMED, "my_site").is_err());
        assert!(validate_site_d_tag(KIND_NSITE_NAMED, "-leading").is_err());
        assert!(validate_site_d_tag(KIND_NSITE_NAMED, "trailing-").is_err());

        // KIND_NAPPLET_NAMED allows up to 63-char RFC 1123 labels.
        assert_eq!(
            validate_site_d_tag(KIND_NAPPLET_NAMED, "my-arcade-game").unwrap(),
            Some("my-arcade-game".to_string())
        );
        assert!(validate_site_d_tag(KIND_NAPPLET_NAMED, &"a".repeat(63)).is_ok());
        assert!(validate_site_d_tag(KIND_NAPPLET_NAMED, &"a".repeat(64)).is_err());
        assert!(validate_site_d_tag(KIND_NAPPLET_NAMED, "Bad_Label").is_err());

        // Root site kinds ignore d-tag.
        assert_eq!(validate_site_d_tag(KIND_NSITE_ROOT, "INVALID!").unwrap(), None);
        assert_eq!(validate_site_d_tag(KIND_NAPPLET_ROOT, "").unwrap(), None);
    }

    #[test]
    fn renaming_staged_file_recomputes_mime_and_rejects_invalid_or_duplicate_paths() {
        let mut slot = StagedSiteFile {
            id: 1,
            site_path: "/app.txt".to_string(),
            mime_type: content_type_for_site_path("/app.txt").to_string(),
            bytes: b"console.log(1);".to_vec(),
        };
        assert_eq!(slot.mime_type, "text/plain; charset=utf-8");

        update_staged_file_path(&mut slot, "/app.js".to_string());
        assert_eq!(slot.site_path, "/app.js");
        assert_eq!(slot.mime_type, "application/javascript; charset=utf-8");

        let prepared = prepare_staged_files_for_upload(&[slot.clone()]).expect("valid bundle");
        assert_eq!(prepared.len(), 1);
        assert_eq!(prepared[0].site_path, "/app.js");
        assert_eq!(prepared[0].mime_type, "application/javascript; charset=utf-8");

        // Invalid edited path aborts before Blossom upload.
        let mut bad = slot.clone();
        bad.id = 2;
        bad.site_path = "../etc/passwd".to_string();
        assert!(prepare_staged_files_for_upload(&[bad.clone()]).is_err());
        assert!(validate_staged_file_errors(&[bad]).contains_key(&2));

        // Bare root "/" or empty path aborts before Blossom upload.
        let mut bare_root = slot.clone();
        bare_root.site_path = "/".to_string();
        assert!(prepare_staged_files_for_upload(&[bare_root]).is_err());

        // Duplicate normalized paths ("app.js" vs "/app.js") abort before upload.
        let dup = StagedSiteFile {
            id: 3,
            site_path: "app.js".to_string(),
            mime_type: "text/plain; charset=utf-8".to_string(),
            bytes: b"console.log(2);".to_vec(),
        };
        assert!(prepare_staged_files_for_upload(&[slot.clone(), dup.clone()]).is_err());
        let dup_errors = validate_staged_file_errors(&[slot, dup]);
        assert!(dup_errors.contains_key(&1));
        assert!(dup_errors.contains_key(&3));

        // Empty file list aborts.
        assert!(prepare_staged_files_for_upload(&[]).is_err());
    }
}
